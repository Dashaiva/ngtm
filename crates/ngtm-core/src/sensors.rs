//! 8.3 Pluggable user-mode hardware sensor bridge — pure core model.
//!
//! Owner roadmap: deliver enthusiast thermals (CPU package temp/power, fan RPM, GPU
//! core/hotspot/VRAM temp) with **zero Ring 0 drivers**. This crate holds the data model
//! only; the platform layer fills it from user-mode providers (NVML / ADLX / HWiNFO shared
//! memory). The cardinal rule: **never display a fake `0°C`** — an unavailable sensor is
//! simply absent from `readings`, so the UI omits it cleanly.

/// Physical unit of a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorUnit {
    Celsius,
    Watts,
    Rpm,
    Megahertz,
    Percent,
}

impl SensorUnit {
    pub fn suffix(&self) -> &'static str {
        match self {
            SensorUnit::Celsius => "°C",
            SensorUnit::Watts => "W",
            SensorUnit::Rpm => " RPM",
            SensorUnit::Megahertz => " MHz",
            SensorUnit::Percent => "%",
        }
    }
}

/// What a reading measures. Drives UI placement (CPU card vs GPU card) and formatting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorKind {
    CpuPackageTemp,
    CpuPackagePower,
    CpuClock,
    GpuCoreTemp,
    GpuHotspotTemp,
    GpuVramTemp,
    GpuPower,
    /// A fan speed (RPM); `label` names the fan.
    FanRpm,
}

impl SensorKind {
    /// True for kinds that belong on the CPU card, false for GPU.
    pub fn is_cpu(&self) -> bool {
        matches!(
            self,
            SensorKind::CpuPackageTemp | SensorKind::CpuPackagePower | SensorKind::CpuClock
        )
    }
}

/// One sensor reading: kind + human label + value + unit.
#[derive(Debug, Clone, PartialEq)]
pub struct SensorReading {
    pub kind: SensorKind,
    pub label: String,
    pub value: f64,
    pub unit: SensorUnit,
}

impl SensorReading {
    pub fn new(kind: SensorKind, label: impl Into<String>, value: f64, unit: SensorUnit) -> Self {
        Self { kind, label: label.into(), value, unit }
    }

    /// Rendered value with unit suffix, one decimal for non-RPM, integer for RPM.
    pub fn display(&self) -> String {
        match self.unit {
            SensorUnit::Rpm => format!("{}{}", self.value.round() as i64, self.unit.suffix()),
            _ => format!("{:.1}{}", self.value, self.unit.suffix()),
        }
    }
}

/// Which provider produced a snapshot (for status/attribution). `None` = no provider live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SensorSource {
    Nvml,
    Hwinfo,
    #[default]
    None,
}

/// A point-in-time sensor snapshot. Empty `readings` = no provider returned anything
/// (graceful no-op, never a fake zero).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SensorSnapshot {
    pub readings: Vec<SensorReading>,
    pub source: SensorSource,
}

impl SensorSnapshot {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.readings.is_empty()
    }

    /// First reading of a kind (None when absent).
    pub fn get(&self, kind: SensorKind) -> Option<&SensorReading> {
        self.readings.iter().find(|r| r.kind == kind)
    }

    /// Merge another snapshot's readings in (first source wins on kind collision).
    pub fn merge(&mut self, other: SensorSnapshot) {
        for r in other.readings {
            if !self.readings.iter().any(|e| e.kind == r.kind && e.label == r.label) {
                self.readings.push(r);
            }
        }
        if self.source == SensorSource::None {
            self.source = other.source;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_snapshot_is_empty_and_defaults_to_none() {
        let s = SensorSnapshot::empty();
        assert!(s.is_empty());
        assert_eq!(s.source, SensorSource::None);
        assert!(s.get(SensorKind::GpuCoreTemp).is_none());
    }

    #[test]
    fn get_finds_a_reading_and_display_formats_units() {
        let mut s = SensorSnapshot::empty();
        s.readings.push(SensorReading::new(
            SensorKind::GpuCoreTemp,
            "GPU Core",
            57.0,
            SensorUnit::Celsius,
        ));
        s.readings.push(SensorReading::new(SensorKind::FanRpm, "Fan1", 1450.0, SensorUnit::Rpm));
        assert_eq!(s.get(SensorKind::GpuCoreTemp).unwrap().display(), "57.0°C");
        assert_eq!(s.get(SensorKind::FanRpm).unwrap().display(), "1450 RPM");
        assert!(s.get(SensorKind::CpuPackageTemp).is_none(), "absent stays absent");
    }

    #[test]
    fn merge_does_not_duplicate_kinds_and_tracks_source() {
        let mut a = SensorSnapshot::empty();
        a.readings
            .push(SensorReading::new(SensorKind::GpuCoreTemp, "GPU Core", 50.0, SensorUnit::Celsius));
        let mut b = SensorSnapshot::empty();
        b.source = SensorSource::Hwinfo;
        b.readings
            .push(SensorReading::new(SensorKind::CpuPackageTemp, "CPU Package", 44.0, SensorUnit::Celsius));
        b.readings
            .push(SensorReading::new(SensorKind::GpuCoreTemp, "GPU Core", 99.0, SensorUnit::Celsius));
        a.merge(b);
        assert_eq!(a.source, SensorSource::Hwinfo, "empty source adopts the merged one");
        assert_eq!(a.readings.len(), 2, "GPU Core not duplicated");
        assert_eq!(a.get(SensorKind::GpuCoreTemp).unwrap().value, 50.0, "first source wins");
        assert_eq!(a.get(SensorKind::CpuPackageTemp).unwrap().value, 44.0);
    }

    #[test]
    fn cpu_kind_classification() {
        assert!(SensorKind::CpuPackageTemp.is_cpu());
        assert!(SensorKind::CpuPackagePower.is_cpu());
        assert!(!SensorKind::GpuCoreTemp.is_cpu());
        assert!(!SensorKind::FanRpm.is_cpu());
    }
}