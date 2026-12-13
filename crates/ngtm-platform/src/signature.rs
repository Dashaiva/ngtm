//! 8.5b: Authenticode signature verification with a (path, mtime, size)-keyed cache.
//!
//! Pure model: [`SigVerdict`] + [`SigCache`] (bounded, insertion-ordered, unit-tested).
//! Live: [`verify_signature`] via `WinVerifyTrust` (wintrust.dll) — `TRUST_E_NOSIGNATURE`
//! maps to `Unsigned`, success to `Signed`, anything else to `Unknown` (R6: never guess,
//! an unreadable file is Unknown, not Unsigned). The cache exists so repeat inspections
//! of an unchanged file never re-read the disk.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// What a file's Authenticode signature looks like. `Unsigned` means the file exists and
/// was verified as carrying NO signature; `Unknown` means the check could not run
/// (missing file, access denied, unexpected trust-engine failure).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SigVerdict {
    Signed,
    Unsigned,
    Unknown,
}

impl SigVerdict {
    /// Rendered label for the Details sheet.
    pub fn label(self) -> &'static str {
        match self {
            SigVerdict::Signed => "Signed",
            SigVerdict::Unsigned => "Unsigned",
            SigVerdict::Unknown => "—",
        }
    }
}

/// Cache key: path + last-write time (seconds) + size. Any change invalidates the entry.
pub type SigCacheKey = (String, i64, u64);

/// Bounded (path, mtime, size) → verdict cache. Insertion-ordered: when full, the oldest
/// entry is evicted first. Pure — no Win32, fully unit-testable.
#[derive(Debug, Default)]
pub struct SigCache {
    map: HashMap<SigCacheKey, SigVerdict>,
    order: VecDeque<SigCacheKey>,
    cap: usize,
}

impl SigCache {
    pub fn new(cap: usize) -> SigCache {
        SigCache {
            map: HashMap::new(),
            order: VecDeque::new(),
            cap: cap.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Look up a cached verdict. Hit = `Some(SigVerdict)`; a changed file (key mismatch)
    /// simply misses — stale entries are overwritten on the next `put`.
    pub fn get(&self, key: &SigCacheKey) -> Option<SigVerdict> {
        self.map.get(key).copied()
    }

    /// Insert/overwrite. Overwriting an existing key keeps its original position in the
    /// eviction order (the entry was "inserted" then); new keys go to the back. When the
    /// cache exceeds its capacity the oldest entry is evicted.
    pub fn put(&mut self, key: SigCacheKey, verdict: SigVerdict) {
        if self.map.insert(key.clone(), verdict).is_none() {
            self.order.push_back(key);
            while self.order.len() > self.cap {
                if let Some(old) = self.order.pop_front() {
                    self.map.remove(&old);
                }
            }
        }
    }
}

/// (mtime-seconds, size) for `path`, or `None` when the file can't be stat'ed (R6).
pub fn file_key_of(path: &str) -> Option<SigCacheKey> {
    let meta = std::fs::metadata(path).ok()?;
    let size = meta.len();
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs() as i64;
    Some((path.to_string(), mtime, size))
}

/// `TRUST_E_NOSIGNATURE` — the file carries no Authenticode signature.
const TRUST_E_NOSIGNATURE: i32 = 0x800B_0100u32 as i32;

/// Verify `path` with `WinVerifyTrust` (no UI, no revocation checks — the fastest read).
/// `Signed` on success, `Unsigned` on `TRUST_E_NOSIGNATURE`, `Unknown` on any other
/// failure (missing file, access denied, engine error). Never panics (R6).
pub fn verify_signature(path: &str) -> SigVerdict {
    // SAFETY: WinVerifyTrust is called with a stack-local WINTRUST_FILE_INFO/WINTRUST_DATA
    // pair whose pointers all live until the call returns; the wide path buffer outlives
    // the call. hwnd = null (no UI), state action = ignore (no cache writes by the API).
    unsafe {
        let mut wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        let mut fi = windows_sys::Win32::Security::WinTrust::WINTRUST_FILE_INFO {
            cbStruct: std::mem::size_of::<windows_sys::Win32::Security::WinTrust::WINTRUST_FILE_INFO>() as u32,
            pcwszFilePath: wide.as_ptr(),
            hFile: std::ptr::null_mut(),
            pgKnownSubject: std::ptr::null_mut(),
        };
        let mut data = windows_sys::Win32::Security::WinTrust::WINTRUST_DATA {
            cbStruct: std::mem::size_of::<windows_sys::Win32::Security::WinTrust::WINTRUST_DATA>() as u32,
            pPolicyCallbackData: std::ptr::null_mut(),
            pSIPClientData: std::ptr::null_mut(),
            dwUIChoice: windows_sys::Win32::Security::WinTrust::WTD_UI_NONE,
            fdwRevocationChecks: windows_sys::Win32::Security::WinTrust::WTD_REVOKE_NONE,
            dwUnionChoice: windows_sys::Win32::Security::WinTrust::WTD_CHOICE_FILE,
            Anonymous: windows_sys::Win32::Security::WinTrust::WINTRUST_DATA_0 {
                pFile: &mut fi,
            },
            dwStateAction: windows_sys::Win32::Security::WinTrust::WTD_STATEACTION_IGNORE,
            hWVTStateData: std::ptr::null_mut(),
            pwszURLReference: std::ptr::null_mut(),
            dwProvFlags: 0,
            dwUIContext: 0,
            pSignatureSettings: std::ptr::null_mut(),
        };
        let mut action = windows_sys::Win32::Security::WinTrust::WINTRUST_ACTION_GENERIC_VERIFY_V2;
        let hr = windows_sys::Win32::Security::WinTrust::WinVerifyTrust(
            std::ptr::null_mut(),
            &mut action,
            &mut data as *mut windows_sys::Win32::Security::WinTrust::WINTRUST_DATA
                as *mut std::ffi::c_void,
        );
        if hr == 0 {
            SigVerdict::Signed
        } else if hr == TRUST_E_NOSIGNATURE {
            SigVerdict::Unsigned
        } else {
            SigVerdict::Unknown
        }
    }
}

/// Cache-first verify: stat the file for the key, hit the cache, else verify + store.
/// A file that can't be stat'ed verifies as `Unknown` (no cache entry — nothing to key on).
pub fn verify_cached(cache: &mut SigCache, path: &str) -> SigVerdict {
    let Some(key) = file_key_of(path) else {
        return SigVerdict::Unknown;
    };
    if let Some(v) = cache.get(&key) {
        return v;
    }
    let v = verify_signature(path);
    cache.put(key, v);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verdict_labels() {
        assert_eq!(SigVerdict::Signed.label(), "Signed");
        assert_eq!(SigVerdict::Unsigned.label(), "Unsigned");
        assert_eq!(SigVerdict::Unknown.label(), "—");
    }

    #[test]
    fn cache_hit_miss_and_eviction() {
        let mut c = SigCache::new(2);
        let k1 = ("a".to_string(), 1, 10);
        let k2 = ("b".to_string(), 2, 20);
        let k3 = ("c".to_string(), 3, 30);
        c.put(k1.clone(), SigVerdict::Signed);
        c.put(k2.clone(), SigVerdict::Unsigned);
        assert_eq!(c.get(&k1), Some(SigVerdict::Signed));
        assert_eq!(c.len(), 2);
        // Overwrite keeps size, verdict changes.
        c.put(k1.clone(), SigVerdict::Unknown);
        assert_eq!(c.get(&k1), Some(SigVerdict::Unknown));
        assert_eq!(c.len(), 2);
        // Overflow evicts the oldest (k1).
        c.put(k3.clone(), SigVerdict::Signed);
        assert_eq!(c.len(), 2);
        assert_eq!(c.get(&k1), None, "oldest evicted");
        assert_eq!(c.get(&k2), Some(SigVerdict::Unsigned));
        assert_eq!(c.get(&k3), Some(SigVerdict::Signed));
    }

    #[test]
    fn file_key_changes_with_content() {
        let dir = std::env::temp_dir();
        let p = dir.join("ngtm_sig_test_file.txt");
        std::fs::write(&p, b"one").unwrap();
        let s = std::fs::metadata(&p).unwrap();
        let k1 = file_key_of(p.to_str().unwrap()).expect("stat works");
        assert_eq!(k1.2, 3, "size tracked");
        // Rewrite with different content: mtime/size key changes (or at least size does).
        std::fs::write(&p, b"two-longer").unwrap();
        let _ = s;
        let k2 = file_key_of(p.to_str().unwrap()).expect("stat works");
        assert_ne!(k1, k2, "changed file gets a new key");
        let _ = std::fs::remove_file(&p);
    }

    /// Live probe (#[ignore]): a known-signed system file verifies Signed, a fresh
    /// UNSIGNED-but-well-formed PE (copy of whoami.exe with the signature stripped →
    /// TRUST_E_NOSIGNATURE) verifies Unsigned, a missing path is Unknown. Garbage files
    /// are NOT unsigned — the engine reports TRUST_E_SUBJECT_NOT_TRUSTED for them, which
    /// maps to Unknown (R7: never guess). Run manually once.
    #[test]
    #[ignore]
    fn live_verify_signature() {
        let sys = "C:\\Windows\\System32\\kernel32.dll";
        if Path::new(sys).exists() {
            assert_eq!(verify_signature(sys), SigVerdict::Signed);
        }
        let dir = std::env::temp_dir();
        let src = "C:\\Windows\\System32\\whoami.exe";
        let p = dir.join("ngtm_sig_unsigned_test.exe");
        if Path::new(src).exists() {
            // Copy a signed PE and blank out the certificate table entry: the file stays
            // a valid PE but carries no Authenticode signature.
            std::fs::copy(src, &p).unwrap();
            let mut bytes = std::fs::read(&p).unwrap();
            if bytes.len() > 0x40 {
                // e_lfanew at 0x3C; PE header at e_lfanew; optional header size at +0x54;
                // data directories start at optional-header + 112; cert table = index 4 (8 bytes).
                let pe = u32::from_le_bytes(bytes[0x3C..0x40].try_into().unwrap()) as usize;
                if pe + 0x108 < bytes.len() {
                    let dd = pe + 0x108 + 4 * 8;
                    if dd + 8 <= bytes.len() {
                        bytes[dd..dd + 8].copy_from_slice(&[0; 8]);
                        std::fs::write(&p, &bytes).unwrap();
                    }
                }
            }
            assert_eq!(verify_signature(p.to_str().unwrap()), SigVerdict::Unsigned);
        }
        let _ = std::fs::remove_file(&p);
        assert_eq!(verify_signature("C:\\definitely\\not\\here.exe"), SigVerdict::Unknown);
    }
}