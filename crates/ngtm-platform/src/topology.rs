//! CPU topology (Phase 7.2): one-shot enumeration via `GetSystemCpuSetInformation`.
//!
//! The rules engine (7.2) labels logical cores, physical cores (SMT siblings), efficiency
//! class (P vs E on hybrid silicon), and the NUMA/L3 grouping (≈ CCD on Ryzen) from this
//! single snapshot. The roadmap calls for querying ONCE at startup — the UI caches the
//! result; nothing here runs on the sampler tick.
//!
//! R6: every failure degrades to an empty list; this module never panics.

use windows_sys::Win32::System::SystemInformation::{
    GetSystemCpuSetInformation, SYSTEM_CPU_SET_INFORMATION,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// One logical CPU set as reported by the scheduler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuSetInfo {
    /// Scheduler CPU-set id — the bit index affinity masks and CPU-set rules use.
    pub id: u32,
    /// Processor group (0 on the common single-group x64 layout).
    pub group: u16,
    pub logical_index: u8,
    /// Physical core index within the group — SMT siblings SHARE this value.
    pub core_index: u8,
    /// NUMA node index (≈ L3 cache group / CCD on Ryzen).
    pub numa_node: u8,
    /// Hybrid efficiency class: 0 = uniform/unknown, 1 = efficiency (E-core),
    /// 2 = performance (P-core).
    pub efficiency_class: u8,
}

/// Snapshot the machine topology. Empty on any failure (R6).
pub fn cpu_topology() -> Vec<CpuSetInfo> {
    let mut needed: u32 = 0;
    // SAFETY: NULL buffer + zero length is the documented size-probe call; it FAILS with
    // ERROR_INSUFFICIENT_BUFFER by design — only `needed` matters. The pseudo process
    // handle scopes the query to the current (system) topology.
    unsafe {
        GetSystemCpuSetInformation(
            std::ptr::null_mut(),
            0,
            &mut needed,
            unsafe { GetCurrentProcess() },
            0,
        )
    };
    if needed == 0 {
        return Vec::new();
    }
    let count = (needed as usize) / std::mem::size_of::<SYSTEM_CPU_SET_INFORMATION>();
    if count == 0 {
        return Vec::new();
    }
    let mut buf = vec![SYSTEM_CPU_SET_INFORMATION::default(); count];
    let mut again: u32 = 0;
    // SAFETY: buf is initialized and sized from the probe; the same handles/flags apply.
    let ok = unsafe {
        GetSystemCpuSetInformation(
            buf.as_mut_ptr(),
            needed,
            &mut again,
            unsafe { GetCurrentProcess() },
            0,
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    buf.iter()
        .map(|info| {
            let cs = unsafe { info.Anonymous.CpuSet };
            CpuSetInfo {
                id: cs.Id,
                group: cs.Group,
                logical_index: cs.LogicalProcessorIndex,
                core_index: cs.CoreIndex,
                numa_node: cs.NumaNodeIndex,
                efficiency_class: cs.EfficiencyClass,
            }
        })
        .collect()
}

/// Identity of a physical core within its group: SMT siblings share the key.
fn core_key(s: &CpuSetInfo) -> (u16, u8) {
    (s.group, s.core_index)
}

/// Distinct physical cores (SMT siblings collapsed).
pub fn physical_core_count(sets: &[CpuSetInfo]) -> usize {
    let mut keys: Vec<(u16, u8)> = sets.iter().map(core_key).collect();
    keys.sort_unstable();
    keys.dedup();
    keys.len()
}

/// "Physical Cores Only (No SMT)" preset: one CPU-set id per physical core. On hybrid
/// machines the highest efficiency class present for the core wins (P over E); ties break
/// on the lowest id. Sorted by id.
pub fn physical_cores_only(sets: &[CpuSetInfo]) -> Vec<u32> {
    // Best candidate per core: (efficiency class, Reverse(id)) — lexicographic max picks
    // the highest class, then the lowest id within it.
    let mut best: std::collections::BTreeMap<(u16, u8), (u8, std::cmp::Reverse<u32>)> =
        std::collections::BTreeMap::new();
    for s in sets {
        let k = core_key(s);
        let cand = (s.efficiency_class, std::cmp::Reverse(s.id));
        match best.get(&k) {
            Some(&cur) if cur >= cand => {}
            _ => {
                best.insert(k, cand);
            }
        }
    }
    let mut picks: Vec<u32> = best.into_values().map(|(_class, rev_id)| rev_id.0).collect();
    picks.sort_unstable();
    picks
}

/// SMT sibling groups with more than one logical CPU: core key -> sorted set ids.
pub fn smt_sibling_map(sets: &[CpuSetInfo]) -> Vec<((u16, u8), Vec<u32>)> {
    let mut map: std::collections::BTreeMap<(u16, u8), Vec<u32>> =
        std::collections::BTreeMap::new();
    for s in sets {
        map.entry(core_key(s)).or_default().push(s.id);
    }
    map.into_iter()
        .filter(|(_, ids)| ids.len() > 1)
        .map(|(k, mut ids)| {
            ids.sort_unstable();
            (k, ids)
        })
        .collect()
}

/// NUMA/L3 grouping: (node -> physical core count), sorted by node.
pub fn node_core_counts(sets: &[CpuSetInfo]) -> Vec<(u8, usize)> {
    let mut map: std::collections::BTreeMap<u8, std::collections::BTreeSet<u8>> =
        std::collections::BTreeMap::new();
    for s in sets {
        map.entry(s.numa_node).or_default().insert(s.core_index);
    }
    map.into_iter().map(|(node, cores)| (node, cores.len())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topology_snapshots_this_machine() {
        let sets = cpu_topology();
        assert!(!sets.is_empty(), "every Windows box has at least one CPU set");
        // Ids are unique.
        let mut ids: Vec<u32> = sets.iter().map(|s| s.id).collect();
        let n = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), n, "CPU-set ids must be unique");
        // Logical count >= physical count, and the preset picks one per physical core.
        let phys = physical_core_count(&sets);
        assert!(phys >= 1 && phys <= n, "physical {phys} vs logical {n}");
        let preset = physical_cores_only(&sets);
        assert_eq!(preset.len(), phys, "one pick per physical core");
        for id in &preset {
            assert!(sets.iter().any(|s| s.id == *id), "preset id {id} exists");
        }
        // SMT siblings (when present) are real subsets of the logical set.
        for (_key, sibs) in smt_sibling_map(&sets) {
            assert!(sibs.len() >= 2);
            for id in sibs {
                assert!(sets.iter().any(|s| s.id == id));
            }
        }
        // NUMA grouping covers every set exactly once.
        let total: usize = node_core_counts(&sets).iter().map(|(_, c)| c).sum();
        assert_eq!(total, phys, "node core counts cover all physical cores");
    }

    #[test]
    fn hybrid_picks_prefer_performance_class() {
        // Synthetic hybrid: core 0 has an E sibling (id 0) and a P sibling (id 1);
        // core 1 is uniform (ids 2,3 SMT).
        let sets = vec![
            CpuSetInfo { id: 0, group: 0, logical_index: 0, core_index: 0, numa_node: 0, efficiency_class: 1 },
            CpuSetInfo { id: 1, group: 0, logical_index: 1, core_index: 0, numa_node: 0, efficiency_class: 2 },
            CpuSetInfo { id: 2, group: 0, logical_index: 2, core_index: 1, numa_node: 0, efficiency_class: 0 },
            CpuSetInfo { id: 3, group: 0, logical_index: 3, core_index: 1, numa_node: 0, efficiency_class: 0 },
        ];
        assert_eq!(physical_core_count(&sets), 2);
        assert_eq!(physical_cores_only(&sets), vec![1, 2], "P-class wins core 0; lowest id core 1");
        // Both cores carry two logicals in this fixture, so both appear as sibling groups.
        assert_eq!(
            smt_sibling_map(&sets),
            vec![((0, 0), vec![0, 1]), ((0, 1), vec![2, 3])]
        );
        assert_eq!(node_core_counts(&sets), vec![(0, 2)]);
    }
}