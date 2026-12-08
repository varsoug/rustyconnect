//! Windows NRPT (Name Resolution Policy Table) split-DNS rules.
//!
//! Writes rule keys under
//! `HKLM\SYSTEM\CurrentControlSet\Services\DnsCache\Parameters\DnsPolicyConfig`
//! and pings `DnsCache` with `SERVICE_CONTROL_PARAMCHANGE` so the new rules
//! take effect without a reboot. Registry layout follows MS-GPNRPT and
//! mirrors kyaky/openprotect's `gp-dns` (Apache-2.0).
//!
//! Every key we create carries the `rustyconnect-` prefix, so `sweep_own`
//! can remove exactly our rules and never touches GPConnect's own
//! `GPConnect:*` rules or Group-Policy-managed ones.

use std::io;
use std::net::IpAddr;
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};
use winreg::{RegKey, RegValue};

const LOCAL_NRPT_PATH: &str =
    r"SYSTEM\CurrentControlSet\Services\DnsCache\Parameters\DnsPolicyConfig";
const GP_NRPT_PATH: &str = r"SOFTWARE\Policies\Microsoft\Windows NT\DNSClient\DnsPolicyConfig";

/// Prefix of every rule key this module creates. `sweep_own` deletes
/// exactly the subkeys starting with it.
const OWN_PREFIX: &str = "rustyconnect-";

/// `ConfigOptions` bitmask: enable the `GenericDNSServers` field.
const CONFIG_OPTIONS_GENERIC_DNS: u32 = 0x8;

/// Wall-clock bound on one `SERVICE_CONTROL_PARAMCHANGE` notification —
/// the SCM can serialise the call behind another service operation for
/// ~30 s, so an unbounded wait would wedge the session worker.
const PARAMCHANGE_TIMEOUT: Duration = Duration::from_secs(10);

static RULE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One split-DNS rule: queries for `namespace` go to `servers`.
/// `namespace` must be a leading-dot form (`.example.com`) matching the
/// domain itself and all subdomains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NrptRule {
    pub namespace: String,
    pub servers: Vec<IpAddr>,
}

fn nrpt_parent() -> io::Result<RegKey> {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    hklm.open_subkey_with_flags(LOCAL_NRPT_PATH, KEY_READ | KEY_WRITE)
        .or_else(|_| {
            // The DnsPolicyConfig key does not exist until the first rule
            // is ever written — create the whole path.
            hklm.create_subkey(LOCAL_NRPT_PATH).map(|(k, _)| k)
        })
}

/// UTF-16LE, NUL-terminated strings, double-NUL list terminator — the
/// on-disk layout of a `REG_MULTI_SZ` value.
fn encode_multi_sz(strings: &[&str]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(64);
    for s in strings {
        for u in s.encode_utf16() {
            buf.extend_from_slice(&u.to_le_bytes());
        }
        buf.extend_from_slice(&[0, 0]);
    }
    buf.extend_from_slice(&[0, 0]);
    buf
}

fn unique_key_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let n = nanos
        ^ (std::process::id() as u64) << 32
        ^ RULE_COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9e3779b97f4a7c15);
    format!("{}{:016x}", OWN_PREFIX, n)
}

/// Normalise a DNS suffix/domain into NRPT namespace form: `.example.com`
/// (leading dot matches the domain and all subdomains).
pub fn namespace_for(domain: &str) -> String {
    let d = domain.trim().trim_start_matches('.').trim_end_matches('.');
    format!(".{d}")
}

/// Does an existing NRPT namespace `foreign` already cover `ns`?
///
/// NRPT namespaces match the domain itself and all subdomains, and the
/// most specific match wins — so a foreign `.ru` rule covers our
/// `.etsp.ru`, and a catch-all (`{.}` / `.` as written by the GPConnect
/// service) covers everything. Both sides are normalised before compare.
/// Pure function — unit-tested without touching the registry.
pub fn namespace_covers(foreign: &str, ns: &str) -> bool {
    fn norm(s: &str) -> String {
        let s = s
            .trim()
            .trim_start_matches('{')
            .trim_end_matches('}')
            .trim()
            .trim_end_matches('.');
        if s.is_empty() {
            // `{.}` / `.` / empty — the catch-all namespace.
            return ".".to_string();
        }
        format!(".{}", s.trim_start_matches('.').to_lowercase())
    }
    let f = norm(foreign);
    let n = norm(ns);
    f == "." || n == f || (n.len() > f.len() && n.ends_with(&f))
}

/// Write one rule key. Returns the created subkey name.
fn write_rule(parent: &RegKey, key_name: &str, rule: &NrptRule) -> io::Result<()> {
    let (rule_key, _) = parent.create_subkey(key_name)?;

    rule_key.set_value("Version", &1u32)?;

    let name_value = RegValue {
        bytes: encode_multi_sz(&[rule.namespace.as_str()]),
        vtype: winreg::enums::REG_MULTI_SZ,
    };
    rule_key.set_raw_value("Name", &name_value)?;

    let joined = rule
        .servers
        .iter()
        .map(|ip| ip.to_string())
        .collect::<Vec<_>>()
        .join(";");
    rule_key.set_value("GenericDNSServers", &joined)?;

    rule_key.set_value("ConfigOptions", &CONFIG_OPTIONS_GENERIC_DNS)?;
    Ok(())
}

/// Install `rules` as NRPT entries and reload `DnsCache`. Returns the
/// created key names — keep them for [`remove`], or rely on [`sweep_own`]
/// (e.g. after a crash) to find them by prefix.
pub fn apply(rules: &[NrptRule]) -> io::Result<Vec<String>> {
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let parent = nrpt_parent()?;
    let mut created = Vec::with_capacity(rules.len());
    for rule in rules {
        let key_name = unique_key_name();
        if let Err(e) = write_rule(&parent, &key_name, rule) {
            // Roll back fully-written keys; the half-written one is
            // removed too so no orphan survives a failed apply.
            for name in created.iter().chain(std::iter::once(&key_name)) {
                let _ = parent.delete_subkey_all(name);
            }
            return Err(e);
        }
        created.push(key_name);
    }
    // A failed reload leaves invisible rules behind; roll back for the
    // same reason as above. An *unconfirmed* reload (timeout) is NOT a
    // failure — the parked notification may still land.
    if let Err(e) = paramchange() {
        if !matches!(e.kind(), io::ErrorKind::TimedOut) {
            for name in &created {
                let _ = parent.delete_subkey_all(name);
            }
            return Err(e);
        }
        tracing::warn!("nrpt: rules written; DnsCache reload unconfirmed: {e}");
    }
    Ok(created)
}

/// Delete previously applied rule keys (exact names from [`apply`]).
/// Unknown/missing keys are ignored — removal is idempotent.
pub fn remove(key_names: &[String]) -> io::Result<()> {
    if key_names.is_empty() {
        return Ok(());
    }
    let parent = nrpt_parent()?;
    let mut removed = false;
    for name in key_names {
        match parent.delete_subkey_all(name) {
            Ok(()) => removed = true,
            Err(ref e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    if removed {
        paramchange()?;
    }
    Ok(())
}

/// Delete every `rustyconnect-*` rule key — used at startup to clean up
/// after a killed/crashed instance, and on disconnect as a belt-and-
/// suspenders sweep. Returns the number of keys removed.
pub fn sweep_own() -> io::Result<usize> {
    let parent = match nrpt_parent() {
        Ok(p) => p,
        Err(ref e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    let mut removed = 0usize;
    let names: Vec<String> = parent.enum_keys().filter_map(|k| k.ok()).collect();
    for name in names {
        if name.starts_with(OWN_PREFIX) {
            match parent.delete_subkey_all(&name) {
                Ok(()) => removed += 1,
                Err(ref e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    if removed > 0 {
        paramchange()?;
    }
    Ok(removed)
}

/// Read the `Name` (REG_MULTI_SZ) namespaces of every existing NRPT rule
/// that is NOT ours. Used to skip applying a rule the GPConnect service
/// (or the user/GPO) already covers.
pub fn foreign_namespaces() -> io::Result<Vec<String>> {
    let parent = match nrpt_parent() {
        Ok(p) => p,
        Err(ref e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for key_name in parent.enum_keys().filter_map(|k| k.ok()) {
        if key_name.starts_with(OWN_PREFIX) {
            continue;
        }
        if let Ok(key) = parent.open_subkey_with_flags(&key_name, KEY_READ) {
            if let Ok(raw) = key.get_raw_value("Name") {
                for s in decode_multi_sz(&raw.bytes) {
                    out.push(s);
                }
            }
        }
    }
    Ok(out)
}

/// Do Group Policy NRPT rules exist? They take precedence over local
/// rules for matching namespaces — worth a warning if we still install.
pub fn gpo_rules_present() -> bool {
    let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
    match hklm.open_subkey_with_flags(GP_NRPT_PATH, KEY_READ) {
        Ok(k) => k.enum_keys().next().is_some(),
        Err(_) => false,
    }
}

/// Decode a `REG_MULTI_SZ` blob: UTF-16LE strings, NUL-separated,
/// double-NUL terminated.
fn decode_multi_sz(bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = Vec::new();
    let (pairs, _) = bytes.as_chunks::<2>();
    for pair in pairs {
        let u = u16::from_le_bytes(*pair);
        if u == 0 {
            if !cur.is_empty() {
                out.push(String::from_utf16_lossy(&cur));
                cur.clear();
            }
        } else {
            cur.push(u);
        }
    }
    out
}

/// `ControlService(DnsCache, SERVICE_CONTROL_PARAMCHANGE)` on a bounded
/// thread — the SCM can park the call for tens of seconds, so the wait
/// is capped and an expiry is reported as `TimedOut` (unconfirmed, not
/// failed: the notification may still land).
fn paramchange() -> io::Result<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("nrpt-paramchange".into())
        .spawn(move || {
            let _ = tx.send(scm_paramchange());
        })
        .map_err(io::Error::other)?;
    match rx.recv_timeout(PARAMCHANGE_TIMEOUT) {
        Ok(res) => res,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "DnsCache reload notification unconfirmed (SCM busy)",
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(io::Error::other("DnsCache reload notifier thread died"))
        }
    }
}

fn scm_paramchange() -> io::Result<()> {
    use windows_sys::Win32::Foundation::GetLastError;
    use windows_sys::Win32::System::Services::{
        CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, SC_MANAGER_CONNECT,
        SERVICE_CONTROL_PARAMCHANGE, SERVICE_PAUSE_CONTINUE, SERVICE_STATUS,
    };

    let svc_name: Vec<u16> = "DnsCache\0".encode_utf16().collect();
    unsafe {
        let scm = OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return Err(io::Error::from_raw_os_error(GetLastError() as i32));
        }
        let svc = OpenServiceW(scm, svc_name.as_ptr(), SERVICE_PAUSE_CONTINUE);
        if svc.is_null() {
            let err = GetLastError();
            CloseServiceHandle(scm);
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        let mut status: SERVICE_STATUS = std::mem::zeroed();
        let ok = ControlService(svc, SERVICE_CONTROL_PARAMCHANGE, &mut status);
        let err = if ok == 0 { GetLastError() } else { 0 };
        CloseServiceHandle(svc);
        CloseServiceHandle(scm);
        if ok == 0 {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_sz_roundtrip() {
        let bytes = encode_multi_sz(&[".etsp.ru", "example.com"]);
        assert_eq!(decode_multi_sz(&bytes), vec![".etsp.ru", "example.com"]);
        assert_eq!(decode_multi_sz(&encode_multi_sz(&[])), Vec::<String>::new());
    }

    #[test]
    fn namespace_for_normalises() {
        assert_eq!(namespace_for("etsp.ru"), ".etsp.ru");
        assert_eq!(namespace_for(".ETSP.ru."), ".ETSP.ru");
        assert_eq!(namespace_for("  a.b.c  "), ".a.b.c");
    }

    #[test]
    fn own_prefix_is_namespaced() {
        // sweep_own only deletes keys with our prefix — guard against a
        // future refactor accidentally matching GPConnect's rules.
        assert!("rustyconnect-deadbeef".starts_with(OWN_PREFIX));
        assert!(!"GPConnect:abc".starts_with(OWN_PREFIX));
    }

    #[test]
    fn namespace_covers_exact_and_case() {
        assert!(namespace_covers(".etsp.ru", ".etsp.ru"));
        assert!(namespace_covers("etsp.ru", ".ETSP.RU"));
        assert!(!namespace_covers(".etsp.ru", ".other.ru"));
    }

    #[test]
    fn namespace_covers_parent_suffix() {
        // NRPT `.ru` matches ru and every subdomain, so it covers .etsp.ru.
        assert!(namespace_covers(".ru", ".etsp.ru"));
        assert!(namespace_covers(".example.com", ".sub.example.com"));
        // Dot boundary: .sp.ru must NOT cover .etsp.ru.
        assert!(!namespace_covers(".sp.ru", ".etsp.ru"));
        assert!(!namespace_covers(".notexample.com", ".example.com"));
    }

    #[test]
    fn namespace_covers_catch_all() {
        // The GPConnect service writes its catch-all as `{.}` in the
        // PowerShell view; the registry blob may hold `.` instead.
        for catch_all in ["{.}", ".", "{}", ""] {
            assert!(
                namespace_covers(catch_all, ".etsp.ru"),
                "{catch_all:?} should cover everything"
            );
        }
        assert!(!namespace_covers(".etsp.ru", "{.}"));
    }

    /// Best-effort registry round-trip: apply one `rustyconnect-` rule,
    /// see it listed, then remove it. Requires an elevated test run —
    /// unelevated it returns early on the permission error, so it never
    /// fails on CI/dev machines.
    #[test]
    fn registry_roundtrip_selftest() {
        let rule = NrptRule {
            namespace: ".rustyconnect-selftest.invalid".to_string(),
            servers: vec!["192.0.2.1".parse().unwrap()],
        };
        let keys = match apply(std::slice::from_ref(&rule)) {
            Ok(k) => k,
            Err(ref e) if e.kind() == io::ErrorKind::PermissionDenied => return,
            Err(e) => panic!("apply failed: {e}"),
        };
        assert_eq!(keys.len(), 1);
        assert!(keys[0].starts_with(OWN_PREFIX));
        // foreign_namespaces() skips our own keys by design — verify the
        // rule landed by reading the subkey directly.
        let parent = nrpt_parent().expect("parent");
        let rule_key = parent
            .open_subkey_with_flags(&keys[0], KEY_READ)
            .expect("rule key");
        let raw = rule_key.get_raw_value("Name").expect("Name value");
        assert_eq!(decode_multi_sz(&raw.bytes), vec![rule.namespace.clone()]);
        remove(&keys).expect("remove");
        assert!(parent.open_subkey_with_flags(&keys[0], KEY_READ).is_err());
        // Sweep must be a no-op now (nothing of ours left behind).
        assert_eq!(sweep_own().expect("sweep"), 0);
    }
}
