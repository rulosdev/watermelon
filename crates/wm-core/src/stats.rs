//! Agentless server monitoring: one shell command, parsed here.
//!
//! The probe prints marked sections (`@@wm:<name>` lines) so that anything a login
//! shell prints first (banners, MOTD) is ignored, and so that a missing tool only
//! empties its own section (BSD has no /proc, Alpine has busybox, many containers have
//! no systemd).

use std::collections::{HashMap, HashSet};

use serde::Serialize;

/// A POSIX sh command that prints everything `parse` needs, in marked sections.
///
/// It is wrapped in `sh -c '…'` and kept on one line without single quotes,
/// backslashes or `!`, so it runs the same whether the account's login shell is sh,
/// bash, zsh, fish or tcsh.
pub const PROBE: &str = concat!(
    "sh -c '",
    "export LC_ALL=C LANG=C; m() { echo; echo \"@@wm:$1\"; }; ",
    "m os; cat /etc/os-release 2>/dev/null || cat /usr/lib/os-release 2>/dev/null; ",
    "m sys; uname -s 2>/dev/null; ",
    "m kernel; uname -r 2>/dev/null; ",
    "m hostname; hostname 2>/dev/null || uname -n 2>/dev/null; ",
    "m uptime; cat /proc/uptime 2>/dev/null; ",
    "m stat; head -n 1 /proc/stat 2>/dev/null; ",
    "m nproc; nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null; ",
    "m loadavg; cat /proc/loadavg 2>/dev/null || sysctl -n vm.loadavg 2>/dev/null; ",
    "m meminfo; cat /proc/meminfo 2>/dev/null; ",
    "m df; df -PTk -x tmpfs -x devtmpfs -x overlay -x squashfs 2>/dev/null || df -Pk 2>/dev/null; ",
    "m net; cat /proc/net/dev 2>/dev/null; ",
    "if ps -eo pid=,user=,pcpu=,pmem=,args= --sort=-pcpu >/dev/null 2>&1; ",
    "then m ps; ps -eo pid=,user=,pcpu=,pmem=,args= --sort=-pcpu 2>/dev/null | head -n 16; ",
    "elif ps -Ao pid=,user=,pcpu=,pmem=,args= >/dev/null 2>&1; ",
    "then m ps; ps -Ao pid=,user=,pcpu=,pmem=,args= 2>/dev/null | sort -k3 -nr | head -n 16; ",
    "elif top -bn1 >/dev/null 2>&1; then m pslist; top -bn1 2>/dev/null | head -n 30; ",
    "else m pslist; ps -o pid,user,args 2>/dev/null | head -n 30; fi; ",
    "m services; if command -v systemctl >/dev/null 2>&1; ",
    "then systemctl list-units --type=service --state=running --no-pager --no-legend --plain 2>/dev/null | head -n 200; fi; ",
    "m end",
    "'"
);

const MARKER: &str = "@@wm:";
/// Processes reported per sample.
const TOP_PROCESSES: usize = 15;
/// What one sample keeps at most. The output is already capped in bytes, but a server can
/// still print thousands of short lines: the lists stay small, whatever it sends.
const MAX_DISKS: usize = 64;
const MAX_INTERFACES: usize = 64;
const MAX_SERVICES: usize = 200;
/// Process lines parsed before the busiest are picked.
const MAX_PROCESS_LINES: usize = 4096;
/// Long command lines (browsers, JVMs) are cut to this many characters.
const MAX_COMMAND_CHARS: usize = 512;

/// File system types that are not real storage.
const PSEUDO_FS: &[&str] = &[
    "tmpfs", "devtmpfs", "overlay", "squashfs", "ramfs", "efivarfs", "devfs", "proc", "sysfs", "cgroup", "cgroup2", "autofs", "nullfs",
    "fdescfs",
];
/// Devices (first df column) that mean the same when the type column is missing.
const PSEUDO_SOURCES: &[&str] = &["tmpfs", "devtmpfs", "overlay", "shm", "none", "udev", "devfs", "cgroup", "map", "run"];

#[derive(Clone, Debug, Default)]
pub struct RawSample {
    pub taken_at_ms: i64,
    os_name: String,
    os_id: String,
    sys: String,
    kernel: String,
    hostname: String,
    uptime_secs: Option<u64>,
    /// Cumulative jiffies from /proc/stat: (total, idle + iowait).
    cpu: Option<(u64, u64)>,
    cores: u32,
    load: [f32; 3],
    mem_total: u64,
    mem_available: Option<u64>,
    mem_free_estimate: u64,
    swap_total: u64,
    swap_free: u64,
    disks: Vec<Disk>,
    /// Cumulative byte counters per interface: (name, rx, tx).
    net: Vec<(String, u64, u64)>,
    processes: Vec<Process>,
    services: Vec<Service>,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Disk {
    pub mount: String,
    /// File system type, or the device when the server's df cannot print types.
    pub fs: String,
    pub size: u64,
    pub used: u64,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Process {
    pub pid: u32,
    pub user: String,
    pub cpu: f32,
    pub mem: f32,
    pub command: String,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct Service {
    pub name: String,
    pub state: String,
    pub sub: String,
    pub description: String,
}

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ServerStats {
    pub os_name: String,
    pub os_id: String,
    pub kernel: String,
    pub hostname: String,
    pub uptime_secs: u64,
    pub cores: u32,
    pub cpu_percent: Option<f32>,
    pub load: [f32; 3],
    pub mem_total: u64,
    pub mem_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    pub disks: Vec<Disk>,
    pub net_rx_bps: Option<f64>,
    pub net_tx_bps: Option<f64>,
    pub processes: Vec<Process>,
    pub services: Vec<Service>,
    pub sampled_at: i64,
}

/// Splits probe output into its sections. Text before the first marker is dropped.
fn sections(output: &str) -> HashMap<&str, Vec<&str>> {
    let mut map: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut current: Option<&str> = None;
    for line in output.lines() {
        let line = line.trim_end_matches('\r');
        if let Some(name) = line.strip_prefix(MARKER) {
            let name = name.trim();
            map.entry(name).or_default();
            current = Some(name);
            continue;
        }
        if let Some(name) = current
            && !line.trim().is_empty()
        {
            map.entry(name).or_default().push(line);
        }
    }
    map
}

pub fn parse(output: &str, taken_at_ms: i64) -> crate::Result<RawSample> {
    let s = sections(output);
    if s.is_empty() {
        return Err(crate::error::invalid("unexpected monitoring output"));
    }
    let lines = |name: &str| s.get(name).map(Vec::as_slice).unwrap_or(&[]);
    let first = |name: &str| lines(name).first().map(|l| l.trim().to_string()).unwrap_or_default();

    let mut r = RawSample { taken_at_ms, ..Default::default() };
    parse_os_release(lines("os"), &mut r);
    r.sys = first("sys");
    r.kernel = first("kernel");
    r.hostname = first("hostname");
    r.uptime_secs = first("uptime").split_whitespace().next().and_then(|v| v.parse::<f64>().ok()).map(|v| v as u64);
    r.cpu = parse_proc_stat(&first("stat"));
    r.cores = first("nproc").parse().unwrap_or(0);
    r.load = parse_load(&first("loadavg"));
    parse_meminfo(lines("meminfo"), &mut r);
    r.disks = parse_df(lines("df"));
    r.net = parse_net_dev(lines("net"));
    r.processes = if s.contains_key("ps") { parse_ps(lines("ps")) } else { parse_ps_table(lines("pslist")) };
    r.processes.retain(|p| !is_probe_process(&p.command));
    r.processes.truncate(TOP_PROCESSES);
    for p in &mut r.processes {
        if let Some((cut, _)) = p.command.char_indices().nth(MAX_COMMAND_CHARS) {
            p.command.truncate(cut);
            p.command.push('…');
        }
    }
    r.services = parse_services(lines("services"));
    Ok(r)
}

/// CPU% and network rates need the previous sample.
pub fn compute(prev: Option<&RawSample>, cur: &RawSample) -> ServerStats {
    let cpu_percent = prev.and_then(|p| {
        let (pt, pi) = p.cpu?;
        let (ct, ci) = cur.cpu?;
        let dt = ct.checked_sub(pt)?;
        let di = ci.checked_sub(pi)?;
        if dt == 0 {
            return None;
        }
        Some(((dt.saturating_sub(di)) as f64 / dt as f64 * 100.0).clamp(0.0, 100.0) as f32)
    });
    let (net_rx_bps, net_tx_bps) = match prev {
        Some(p) if cur.taken_at_ms > p.taken_at_ms && !cur.net.is_empty() => {
            let secs = (cur.taken_at_ms - p.taken_at_ms) as f64 / 1000.0;
            let (mut rx, mut tx, mut matched) = (0u64, 0u64, false);
            let before: HashMap<&str, (u64, u64)> = p.net.iter().map(|(n, r, t)| (n.as_str(), (*r, *t))).collect();
            for (name, crx, ctx) in &cur.net {
                if let Some((prx, ptx)) = before.get(name.as_str()) {
                    // A counter that went down means a reset (reboot, driver reload).
                    if let (Some(drx), Some(dtx)) = (crx.checked_sub(*prx), ctx.checked_sub(*ptx)) {
                        rx = rx.saturating_add(drx);
                        tx = tx.saturating_add(dtx);
                        matched = true;
                    }
                }
            }
            if matched { (Some(rx as f64 / secs), Some(tx as f64 / secs)) } else { (None, None) }
        }
        _ => (None, None),
    };
    let mem_available = cur.mem_available.unwrap_or(cur.mem_free_estimate).min(cur.mem_total);
    let os_name = if !cur.os_name.is_empty() { cur.os_name.clone() } else { cur.sys.clone() };
    let os_id = if !cur.os_id.is_empty() { cur.os_id.clone() } else { cur.sys.to_ascii_lowercase() };
    ServerStats {
        os_name,
        os_id,
        kernel: cur.kernel.clone(),
        hostname: cur.hostname.clone(),
        uptime_secs: cur.uptime_secs.unwrap_or(0),
        cores: cur.cores,
        cpu_percent,
        load: cur.load,
        mem_total: cur.mem_total,
        mem_used: cur.mem_total - mem_available,
        swap_total: cur.swap_total,
        swap_used: cur.swap_total.saturating_sub(cur.swap_free),
        disks: cur.disks.clone(),
        net_rx_bps,
        net_tx_bps,
        processes: cur.processes.clone(),
        services: cur.services.clone(),
        sampled_at: cur.taken_at_ms,
    }
}

fn unquote(v: &str) -> String {
    let v = v.trim();
    let inner =
        v.strip_prefix('"').and_then(|x| x.strip_suffix('"')).or_else(|| v.strip_prefix('\'').and_then(|x| x.strip_suffix('\''))).unwrap_or(v);
    inner.replace("\\\"", "\"").replace("\\$", "$").replace("\\`", "`").replace("\\\\", "\\")
}

fn parse_os_release(lines: &[&str], r: &mut RawSample) {
    let mut kv: HashMap<&str, String> = HashMap::new();
    for l in lines {
        if let Some((k, v)) = l.split_once('=') {
            kv.entry(k.trim()).or_insert_with(|| unquote(v));
        }
    }
    r.os_id = kv.get("ID").map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    r.os_name = kv
        .get("PRETTY_NAME")
        .filter(|s| !s.is_empty())
        .cloned()
        .or_else(|| {
            let name = kv.get("NAME")?;
            Some(match kv.get("VERSION").or_else(|| kv.get("VERSION_ID")) {
                Some(v) if !v.is_empty() => format!("{name} {v}"),
                _ => name.clone(),
            })
        })
        .unwrap_or_default();
}

/// (total, idle) jiffies from the aggregate "cpu" line. Guest time is already counted
/// in user time, so only the first eight fields are summed.
fn parse_proc_stat(line: &str) -> Option<(u64, u64)> {
    let mut it = line.split_whitespace();
    if it.next()? != "cpu" {
        return None;
    }
    let v: Vec<u64> = it.take(8).map(|x| x.parse().unwrap_or(0)).collect();
    if v.len() < 4 {
        return None;
    }
    // Saturating: the numbers come from the server.
    let total = v.iter().fold(0u64, |a, b| a.saturating_add(*b));
    let idle = v[3].saturating_add(v.get(4).copied().unwrap_or(0));
    Some((total, idle))
}

/// "/proc/loadavg" ("0.52 0.41 0.38 1/123 4567") or BSD "{ 0.52 0.41 0.38 }".
fn parse_load(line: &str) -> [f32; 3] {
    let mut out = [0.0f32; 3];
    let nums = line.split_whitespace().filter_map(|t| t.trim_matches(|c| c == '{' || c == '}').parse::<f32>().ok());
    for (slot, v) in out.iter_mut().zip(nums) {
        *slot = v;
    }
    out
}

fn parse_meminfo(lines: &[&str], r: &mut RawSample) {
    let mut kv: HashMap<&str, u64> = HashMap::new();
    for l in lines {
        let Some((k, v)) = l.split_once(':') else { continue };
        let mut parts = v.split_whitespace();
        let Some(n) = parts.next().and_then(|n| n.parse::<u64>().ok()) else { continue };
        let mult = match parts.next() {
            Some(u) if u.eq_ignore_ascii_case("kb") => 1024,
            Some(u) if u.eq_ignore_ascii_case("mb") => 1024 * 1024,
            _ => 1,
        };
        kv.insert(k.trim(), n.saturating_mul(mult));
    }
    let get = |k: &str| kv.get(k).copied().unwrap_or(0);
    r.mem_total = get("MemTotal");
    r.mem_available = kv.get("MemAvailable").copied();
    r.mem_free_estimate = ["MemFree", "Buffers", "Cached", "SReclaimable"].iter().fold(0u64, |a, k| a.saturating_add(get(k)));
    r.swap_total = get("SwapTotal");
    r.swap_free = get("SwapFree");
}

/// `df -PTk` (with a Type column) or `df -Pk`. A device mounted several times (btrfs
/// subvolumes, bind mounts) and a repeated mount point keep only their first line.
fn parse_df(lines: &[&str]) -> Vec<Disk> {
    let mut out: Vec<Disk> = Vec::new();
    let mut mounts: HashSet<String> = HashSet::new();
    let mut sources: HashSet<String> = HashSet::new();
    let mut typed = false;
    for l in lines {
        if out.len() >= MAX_DISKS {
            break;
        }
        let cols: Vec<&str> = l.split_whitespace().collect();
        if cols.first() == Some(&"Filesystem") {
            typed = cols.get(1) == Some(&"Type");
            continue;
        }
        let need = if typed { 7 } else { 6 };
        if cols.len() < need {
            continue;
        }
        let (source, fs_type, nums) = if typed { (cols[0], cols[1], &cols[2..]) } else { (cols[0], "", &cols[1..]) };
        let (Ok(size_k), Ok(used_k)) = (nums[0].parse::<u64>(), nums[1].parse::<u64>()) else { continue };
        // The mount point is the rest of the line after the capacity column (it may contain spaces).
        let Some(mount) = rest_after_fields(l, need - 1) else { continue };
        let pseudo = if typed { PSEUDO_FS.contains(&fs_type) } else { PSEUDO_SOURCES.contains(&source) };
        if pseudo || size_k == 0 || mounts.contains(mount) || sources.contains(source) {
            continue;
        }
        mounts.insert(mount.to_string());
        sources.insert(source.to_string());
        out.push(Disk {
            mount: mount.to_string(),
            fs: if typed { fs_type.to_string() } else { source.to_string() },
            size: size_k.saturating_mul(1024),
            used: used_k.saturating_mul(1024),
        });
    }
    out
}

/// The text after the first `n` whitespace-separated fields of `line`, trimmed.
fn rest_after_fields(line: &str, n: usize) -> Option<&str> {
    let mut rest = line.trim_start();
    for _ in 0..n {
        let end = rest.find(char::is_whitespace)?;
        rest = rest[end..].trim_start();
    }
    let rest = rest.trim_end();
    (!rest.is_empty()).then_some(rest)
}

/// Interfaces whose traffic is already counted on a physical one (or is local only).
fn is_virtual_iface(name: &str) -> bool {
    name == "lo" || ["veth", "docker", "br-", "virbr", "cni", "flannel", "cali", "vnet", "lxcbr", "podman"].iter().any(|p| name.starts_with(p))
}

fn parse_net_dev(lines: &[&str]) -> Vec<(String, u64, u64)> {
    let mut out = Vec::new();
    for l in lines {
        let Some((name, rest)) = l.split_once(':') else { continue };
        let name = name.trim();
        if name.contains('|') || is_virtual_iface(name) {
            continue;
        }
        let f: Vec<u64> = rest.split_whitespace().map(|x| x.parse().unwrap_or(0)).collect();
        if f.len() >= 9 {
            out.push((name.to_string(), f[0], f[8]));
            if out.len() >= MAX_INTERFACES {
                break;
            }
        }
    }
    out
}

/// `ps -eo pid=,user=,pcpu=,pmem=,args=` lines.
fn parse_ps(lines: &[&str]) -> Vec<Process> {
    let mut out: Vec<Process> = lines
        .iter()
        .take(MAX_PROCESS_LINES)
        .filter_map(|l| {
            let mut it = l.split_whitespace();
            let pid = it.next()?.parse().ok()?;
            let user = it.next()?.to_string();
            let cpu = it.next()?.parse().ok()?;
            let mem = it.next()?.parse().ok()?;
            let command = rest_after_fields(l, 4)?.to_string();
            Some(Process { pid, user, cpu, mem, command })
        })
        .collect();
    out.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
    out
}

/// A table with a header row (busybox `top -bn1`, or `ps -o pid,user,args`).
fn parse_ps_table(lines: &[&str]) -> Vec<Process> {
    let Some(hi) = lines.iter().position(|l| {
        let cols: Vec<&str> = l.split_whitespace().collect();
        cols.contains(&"PID") && (cols.contains(&"COMMAND") || cols.contains(&"CMD") || cols.contains(&"ARGS"))
    }) else {
        return Vec::new();
    };
    let header: Vec<&str> = lines[hi].split_whitespace().collect();
    let idx = |names: &[&str]| header.iter().position(|h| names.contains(h));
    let (Some(c_pid), Some(c_cmd)) = (idx(&["PID"]), idx(&["COMMAND", "CMD", "ARGS"])) else { return Vec::new() };
    let c_user = idx(&["USER"]);
    let c_cpu = idx(&["%CPU"]);
    let c_mem = idx(&["%MEM"]);
    let mut out: Vec<Process> = lines[hi + 1..]
        .iter()
        .take(MAX_PROCESS_LINES)
        .filter_map(|l| {
            let cols: Vec<&str> = l.split_whitespace().collect();
            if cols.len() <= c_cmd {
                return None;
            }
            let num = |c: Option<usize>| c.and_then(|i| cols.get(i)).and_then(|v| v.trim_end_matches('%').parse::<f32>().ok()).unwrap_or(0.0);
            Some(Process {
                // The PID column may come after the command one (a short line has none).
                pid: cols.get(c_pid)?.parse().ok()?,
                user: c_user.and_then(|i| cols.get(i)).map(|s| s.to_string()).unwrap_or_default(),
                cpu: num(c_cpu),
                mem: num(c_mem),
                command: rest_after_fields(l, c_cmd)?.to_string(),
            })
        })
        .collect();
    out.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
    out
}

/// The probe's own processes.
fn is_probe_process(command: &str) -> bool {
    command.contains(MARKER)
        || command.starts_with("ps -eo pid=,user=")
        || command.starts_with("ps -Ao pid=,user=")
        || command.starts_with("top -bn1")
}

/// `systemctl list-units --plain --no-legend`: "unit load active sub description".
fn parse_services(lines: &[&str]) -> Vec<Service> {
    lines
        .iter()
        .filter_map(|l| {
            let l = l.trim_start().trim_start_matches(['●', '*']).trim_start();
            let mut it = l.split_whitespace();
            let name = it.next()?.to_string();
            let _load = it.next()?;
            let state = it.next()?.to_string();
            let sub = it.next()?.to_string();
            let description = rest_after_fields(l, 4).unwrap_or("").to_string();
            name.contains('.').then_some(Service { name, state, sub, description })
        })
        .take(MAX_SERVICES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Captured from an Ubuntu 24.04 server (trimmed), with a login banner in front
    /// and a df that printed twice (the first call hit an unreadable mount).
    const UBUNTU: &str = r#"Welcome to Ubuntu 24.04.1 LTS (GNU/Linux 6.8.0-49-generic x86_64)
 * Documentation:  https://help.ubuntu.com

@@wm:os
PRETTY_NAME="Ubuntu 24.04.1 LTS"
NAME="Ubuntu"
VERSION_ID="24.04"
VERSION="24.04.1 LTS (Noble Numbat)"
ID=ubuntu
ID_LIKE=debian

@@wm:sys
Linux

@@wm:kernel
6.8.0-49-generic

@@wm:hostname
web-01

@@wm:uptime
864123.45 3401234.12

@@wm:stat
cpu  1000 50 400 8000 100 10 20 5 30 0

@@wm:nproc
4

@@wm:loadavg
0.52 0.41 0.38 2/345 67890

@@wm:meminfo
MemTotal:        8000000 kB
MemFree:          500000 kB
MemAvailable:    6000000 kB
Buffers:          100000 kB
Cached:          2000000 kB
SwapCached:            0 kB
SwapTotal:       2000000 kB
SwapFree:        1500000 kB
HugePages_Total:       0

@@wm:df
Filesystem     Type  1024-blocks     Used Available Capacity Mounted on
/dev/sda1      ext4     50000000 20000000  27000000      43% /
/dev/sda15     vfat       106858     6186    100673       6% /boot/efi
/dev/sdb1      xfs     100000000 10000000  90000000      10% /mnt/my data
/dev/sda1      ext4     50000000 20000000  27000000      43% /var/lib/docker/bind
tmpfs          tmpfs      800000     1000    799000       1% /run
efivarfs       efivarfs      128       62        62      50% /sys/firmware/efi/efivars
Filesystem     1024-blocks     Used Available Capacity Mounted on
/dev/sda1         50000000 20000000  27000000      43% /

@@wm:net
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 99999999  100000    0    0    0     0          0         0 99999999  100000    0    0    0     0       0          0
  eth0: 1000000    5000    0    0    0     0          0         0   500000    4000    0    0    0     0       0          0
docker0: 777777    100    0    0    0     0          0         0   777777    100    0    0    0     0       0          0
vethab12: 5555    10    0    0    0     0          0         0   5555    10    0    0    0     0       0          0

@@wm:ps
   1234 www-data 25.3  1.2 nginx: worker process
    999 postgres 10.0  5.5 postgres: checkpointer
      1 root      0.0  0.1 /sbin/init splash
   4242 deploy    0.1  0.0 sh -c export LC_ALL=C LANG=C; m() { echo; echo "@@wm:$1"; };
   4243 deploy    0.0  0.0 ps -eo pid=,user=,pcpu=,pmem=,args= --sort=-pcpu

@@wm:services
cron.service                loaded active running Regular background program processing daemon
nginx.service               loaded active running A high performance web server and a reverse proxy server
● ssh.service               loaded active running OpenBSD Secure Shell server

@@wm:end
"#;

    #[test]
    fn parses_a_realistic_ubuntu_sample() {
        let s = parse(UBUNTU, 1_000).unwrap();
        let st = compute(None, &s);
        assert_eq!(st.os_name, "Ubuntu 24.04.1 LTS");
        assert_eq!(st.os_id, "ubuntu");
        assert_eq!(st.kernel, "6.8.0-49-generic");
        assert_eq!(st.hostname, "web-01");
        assert_eq!(st.uptime_secs, 864123);
        assert_eq!(st.cores, 4);
        assert_eq!(st.load, [0.52, 0.41, 0.38]);
        assert_eq!(st.mem_total, 8_000_000 * 1024);
        assert_eq!(st.mem_used, 2_000_000 * 1024);
        assert_eq!(st.swap_total, 2_000_000 * 1024);
        assert_eq!(st.swap_used, 500_000 * 1024);
        assert_eq!(st.cpu_percent, None, "CPU% needs two samples");
        assert_eq!(st.net_rx_bps, None);

        let mounts: Vec<&str> = st.disks.iter().map(|d| d.mount.as_str()).collect();
        assert_eq!(mounts, vec!["/", "/boot/efi", "/mnt/my data"]);
        assert_eq!(st.disks[0].fs, "ext4");
        assert_eq!(st.disks[0].size, 50_000_000 * 1024);
        assert_eq!(st.disks[0].used, 20_000_000 * 1024);

        assert_eq!(st.processes.len(), 3, "{:?}", st.processes);
        assert_eq!(st.processes[0].pid, 1234);
        assert_eq!(st.processes[0].user, "www-data");
        assert_eq!(st.processes[0].cpu, 25.3);
        assert_eq!(st.processes[0].mem, 1.2);
        assert_eq!(st.processes[0].command, "nginx: worker process");
        assert_eq!(st.processes[2].command, "/sbin/init splash");
        let long = UBUNTU.replace("nginx: worker process", &"x".repeat(2000));
        let st_long = compute(None, &parse(&long, 1).unwrap());
        assert_eq!(st_long.processes[0].command.chars().count(), MAX_COMMAND_CHARS + 1);

        assert_eq!(st.services.len(), 3);
        assert_eq!(st.services[1].name, "nginx.service");
        assert_eq!(st.services[1].state, "active");
        assert_eq!(st.services[1].sub, "running");
        assert_eq!(st.services[1].description, "A high performance web server and a reverse proxy server");
        assert_eq!(st.services[2].name, "ssh.service");
    }

    #[test]
    fn rates_from_two_samples() {
        let a = parse(UBUNTU, 10_000).unwrap();
        let later = UBUNTU
            .replace("cpu  1000 50 400 8000 100 10 20 5 30 0", "cpu  1300 50 500 8550 150 10 20 5 30 0")
            .replace("eth0: 1000000", "eth0: 3000000")
            .replace("0   500000    4000", "0   1500000    4000");
        let b = parse(&later, 12_000).unwrap();
        let st = compute(Some(&a), &b);
        // busy = 300 + 100 = 400 of 1000 jiffies.
        assert_eq!(st.cpu_percent, Some(40.0));
        assert_eq!(st.net_rx_bps, Some(1_000_000.0));
        assert_eq!(st.net_tx_bps, Some(500_000.0));
        assert_eq!(st.sampled_at, 12_000);

        // Counters that went backwards (reboot) give no rate instead of garbage.
        let st = compute(Some(&b), &a);
        assert_eq!(st.cpu_percent, None);
        assert_eq!(st.net_rx_bps, None);
    }

    #[test]
    fn tolerates_missing_sections_bsd_and_busybox() {
        let bsd = "@@wm:os\n@@wm:sys\nFreeBSD\n@@wm:kernel\n14.1-RELEASE\n@@wm:hostname\nbsd\n@@wm:uptime\n@@wm:stat\n@@wm:nproc\n8\n@@wm:loadavg\n{ 0.10 0.20 0.30 }\n@@wm:meminfo\n@@wm:df\nFilesystem 1024-blocks Used Avail Capacity Mounted on\n/dev/ada0p2 100000 40000 60000 40% /\ndevfs 1 1 0 100% /dev\n@@wm:net\n@@wm:ps\n  10 root 1.5 0.2 /usr/sbin/syslogd -s\n@@wm:services\n@@wm:end\n";
        let st = compute(None, &parse(bsd, 1).unwrap());
        assert_eq!(st.os_name, "FreeBSD");
        assert_eq!(st.os_id, "freebsd");
        assert_eq!(st.load, [0.1, 0.2, 0.3]);
        assert_eq!(st.cores, 8);
        assert_eq!(st.mem_total, 0);
        assert_eq!(st.disks.len(), 1);
        assert_eq!(st.disks[0].fs, "/dev/ada0p2");
        assert_eq!(st.processes[0].command, "/usr/sbin/syslogd -s");
        assert!(st.services.is_empty());

        let alpine = "@@wm:os\nNAME=\"Alpine Linux\"\nID=alpine\nVERSION_ID=3.20.3\n@@wm:pslist\nMem: 300000K used, 700000K free\nCPU:   2% usr   1% sys\nLoad average: 0.01 0.02 0.00 1/80 123\n  PID  PPID USER     STAT   VSZ %VSZ CPU %CPU COMMAND\n  101     1 root     S     1600   0%   0   3% /usr/sbin/crond -f\n  202     1 nobody   S     9000   1%   1   7% nginx: worker process\n  303   250 me       R     1500   0%   0   0% top -bn1\n";
        let st = compute(None, &parse(alpine, 1).unwrap());
        assert_eq!(st.os_name, "Alpine Linux 3.20.3");
        assert_eq!(st.os_id, "alpine");
        assert_eq!(st.processes.len(), 2);
        assert_eq!(st.processes[0].command, "nginx: worker process");
        assert_eq!(st.processes[0].cpu, 7.0);
        assert_eq!(st.processes[1].user, "root");

        let basic = "@@wm:pslist\nPID   USER     COMMAND\n    1 root     init\n   50 me       -sh\n";
        let st = compute(None, &parse(basic, 1).unwrap());
        assert_eq!(st.processes.len(), 2);
        assert_eq!(st.processes[1].command, "-sh");

        assert!(parse("no markers here\n", 1).is_err());
        assert!(parse("", 1).is_err());
    }

    #[test]
    fn hostile_output_is_bounded() {
        // A header whose PID column comes after the command, and a row too short for it.
        let st = compute(None, &parse("@@wm:pslist\nCOMMAND PID\nx\nsh 12\n", 1).unwrap());
        assert_eq!(st.processes.len(), 1);
        assert_eq!(st.processes[0].pid, 12);

        // Counters at the top of u64 don't overflow (debug builds would panic).
        let big = format!(
            "@@wm:stat\ncpu {m} {m} {m} {m} {m} {m}\n@@wm:meminfo\nMemTotal: {m} kB\nMemFree: {m} kB\nBuffers: {m} kB\nCached: {m} kB\n@@wm:net\n eth0: {m} 0 0 0 0 0 0 0 {m} 0\n eth1: {m} 0 0 0 0 0 0 0 {m} 0\n",
            m = u64::MAX
        );
        let (a, b) = (parse(&big, 0).unwrap(), parse(&big, 1000).unwrap());
        let st = compute(Some(&a), &b);
        assert_eq!(st.mem_total, u64::MAX);
        assert_eq!(st.net_rx_bps, Some(0.0));

        // Long lists are capped, and work stays linear.
        let mut many = String::from("@@wm:df\nFilesystem Type 1024-blocks Used Available Capacity Mounted on\n");
        let mut net = String::from("@@wm:net\n");
        let mut services = String::from("@@wm:services\n");
        let mut ps = String::from("@@wm:ps\n");
        for i in 0..5000 {
            many.push_str(&format!("/dev/d{i} ext4 100 10 90 10% /m{i}\n"));
            net.push_str(&format!("eth{i}: 1 0 0 0 0 0 0 0 1 0\n"));
            services.push_str(&format!("s{i}.service loaded active running S\n"));
            ps.push_str(&format!("{i} u 1.0 1.0 cmd {i}\n"));
        }
        let s = parse(&[many, net, services, ps].concat(), 0).unwrap();
        assert_eq!(s.disks.len(), MAX_DISKS);
        assert_eq!(s.net.len(), MAX_INTERFACES);
        assert_eq!(s.services.len(), MAX_SERVICES);
        assert_eq!(s.processes.len(), TOP_PROCESSES);
    }

    #[test]
    fn probe_is_safe_for_any_login_shell() {
        let inner = PROBE.strip_prefix("sh -c '").and_then(|s| s.strip_suffix('\'')).unwrap();
        assert!(!inner.contains('\''));
        assert!(!inner.contains('\\'));
        assert!(!inner.contains('!'));
        assert!(!inner.contains('\n'));
        for section in ["os", "kernel", "hostname", "uptime", "stat", "nproc", "loadavg", "meminfo", "df", "net", "ps", "services", "end"] {
            assert!(
                inner.contains(&format!("m {section};")) || inner.contains(&format!("m {section}'")) || inner.ends_with(&format!("m {section}")),
                "{section}"
            );
        }
    }

    /// Runs the probe on this machine (Linux CI and dev boxes) and parses the result.
    #[cfg(target_os = "linux")]
    #[test]
    fn probe_runs_locally() {
        let out = std::process::Command::new("sh").arg("-c").arg(PROBE).output().unwrap();
        assert!(out.status.success());
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("@@wm:end"));
        let a = parse(&text, 0).unwrap();
        let st = compute(None, &a);
        assert!(st.mem_total > 0);
        assert!(st.cores > 0);
        assert!(!st.kernel.is_empty());
        assert!(!st.disks.is_empty() || std::path::Path::new("/.dockerenv").exists());
        let out2 = std::process::Command::new("sh").arg("-c").arg(PROBE).output().unwrap();
        let b = parse(&String::from_utf8_lossy(&out2.stdout), 1_000).unwrap();
        let st = compute(Some(&a), &b);
        if let Some(cpu) = st.cpu_percent {
            assert!((0.0..=100.0).contains(&cpu));
        }
        assert!(st.processes.iter().all(|p| !p.command.contains(MARKER)));
    }
}
