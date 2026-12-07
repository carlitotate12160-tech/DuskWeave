//! Owned local responder netns (`dwdevrsp`), narrow `/32` routes, outer guard, and exact cleanup.

use super::probe::{ProbeProcess, emit_event, helper_disposal_unconfirmed};
use duskweave::{Fail, Res};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(super) const TARGET_IPV4: &str = "203.0.114.10";
pub(super) const WRONG_IPV4: &str = "203.0.114.11";
pub(super) const TARGET_PORT: u16 = 443;
pub(super) const WRONG_PORT: u16 = 8443;
const IP_BIN: &str = "/usr/sbin/ip";
const NFT_BIN: &str = "/usr/sbin/nft";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ResponderConfig {
    pub correlation: String,
    pub target_ipv4: String,
    pub wrong_ipv4: String,
    pub target_port: u16,
    pub wrong_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TcpProbeConfig {
    pub correlation: String,
    pub dst_ipv4: String,
    pub dst_port: u16,
    pub timeout_ms: u64,
    pub hold_ms: u64,
}

pub(super) struct ResponderTopology {
    netns: String,
    host_if: String,
    inner_if: String,
    guard_table: String,
    inner_ip: String,
    child: Option<ProbeProcess>,
}

fn write_opt_stdin(child: &mut std::process::Child, stdin_bytes: Option<&[u8]>) -> Res<()> {
    let Some(bytes) = stdin_bytes else {
        return Ok(());
    };
    let mut stdin = child
        .stdin
        .take()
        .ok_or(Fail::Config("topology_stdin_failed"))?;
    stdin
        .write_all(bytes)
        .map_err(|_| Fail::Config("topology_stdin_failed"))
}

fn run_cmd(bin: &str, args: &[&str], stdin_bytes: Option<&[u8]>) -> Res<String> {
    let mut cmd = Command::new(bin);
    cmd.env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .args(args)
        .stdin(if stdin_bytes.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|_| Fail::Config("topology_cmd_spawn_failed"))?;
    write_opt_stdin(&mut child, stdin_bytes)?;
    let out = child
        .wait_with_output()
        .map_err(|_| Fail::Config("topology_cmd_wait_failed"))?;
    if !out.status.success() {
        return Err(Fail::Config("topology_cmd_nonzero"));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub(super) fn outer_guard_rules(
    table: &str,
    attempt_host_if: &str,
    responder_host_if: &str,
) -> String {
    format!(
        "table inet {table} {{\n\
         chain f {{ type filter hook forward priority -10; \
         iifname \"{attempt_host_if}\" oifname \"{responder_host_if}\" ip daddr {{ {TARGET_IPV4}, {WRONG_IPV4} }} accept; \
         iifname \"{attempt_host_if}\" drop; \
         iifname \"{responder_host_if}\" oifname \"{attempt_host_if}\" ip saddr {{ {TARGET_IPV4}, {WRONG_IPV4} }} ct state established accept; \
         oifname \"{responder_host_if}\" drop; }}\n\
         chain o {{ type filter hook output priority -10; ip daddr {{ {TARGET_IPV4}, {WRONG_IPV4} }} oifname != \"{responder_host_if}\" drop; }}\n\
         }}\n"
    )
}

fn check_no_collisions(
    netns: &str,
    host_if: &str,
    guard_table: &str,
    attempt_veth: &str,
) -> Res<()> {
    let paths = [
        format!("/run/netns/{netns}"),
        format!("/sys/class/net/{host_if}"),
        format!("/sys/class/net/{attempt_veth}"),
    ];
    if paths.iter().any(|p| Path::new(p).exists()) {
        return Err(Fail::Config("live_network_collision"));
    }
    if run_cmd(NFT_BIN, &["list", "table", "inet", guard_table], None).is_ok() {
        return Err(Fail::Config("live_network_collision"));
    }
    for cidr in [format!("{TARGET_IPV4}/32"), format!("{WRONG_IPV4}/32")] {
        let out = run_cmd(IP_BIN, &["route", "show", &cidr], None)?;
        if !out.trim().is_empty() {
            return Err(Fail::Config("live_network_collision"));
        }
    }
    Ok(())
}

fn nft_table_absent(guard_table: &str) -> bool {
    let Ok(out) = Command::new(NFT_BIN)
        .env_clear()
        .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
        .args(["list", "table", "inet", guard_table])
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    if out.status.success() {
        return false;
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    stderr.contains("No such file or directory") || stderr.contains("does not exist")
}

/// The setup error stands only when rollback is confirmed.
pub(super) fn partial_setup_error(setup: Fail, rollback: Res<()>) -> Fail {
    match rollback {
        Ok(()) => setup,
        Err(_) => Fail::Unresolved("partial_topology_cleanup_unconfirmed"),
    }
}

impl ResponderTopology {
    pub(super) fn guard_table(&self) -> &str {
        &self.guard_table
    }

    pub(super) fn create(attempt: Uuid) -> Res<Self> {
        let tag = attempt.simple().to_string()[..12].to_owned();
        let netns = format!("dwdevrsp{}", &tag[..8]);
        let host_if = format!("dvrh{}", &tag[..8]);
        let inner_if = format!("dvrn{}", &tag[..8]);
        let guard_table = format!("dwdevgrd{}", &tag[..8]);
        let attempt_veth = format!("dvh{tag}");
        let base = (attempt.as_bytes()[7] & 0xfc).max(4);
        let (host_ip, inner_ip) = (
            format!("10.204.0.{}", base + 1),
            format!("10.204.0.{}", base + 2),
        );
        check_no_collisions(&netns, &host_if, &guard_table, &attempt_veth)?;
        let mut topo = Self {
            netns,
            host_if,
            inner_if,
            guard_table,
            inner_ip,
            child: None,
        };
        match topo
            .setup_netns_and_routes(&host_ip, &attempt_veth)
            .and_then(|()| topo.spawn_responder())
        {
            Ok(()) => Ok(topo),
            Err(e) => Err(partial_setup_error(e, topo.destroy())),
        }
    }

    fn setup_netns_and_routes(&self, host_ip: &str, attempt_veth: &str) -> Res<()> {
        let (h_cidr, i_cidr) = (format!("{host_ip}/30"), format!("{}/30", self.inner_ip));
        let (t_cidr, w_cidr) = (format!("{TARGET_IPV4}/32"), format!("{WRONG_IPV4}/32"));
        let steps: [&[&str]; 13] = [
            &["netns", "add", &self.netns],
            &[
                "link",
                "add",
                &self.host_if,
                "type",
                "veth",
                "peer",
                "name",
                &self.inner_if,
            ],
            &["link", "set", &self.inner_if, "netns", &self.netns],
            &["addr", "add", &h_cidr, "dev", &self.host_if],
            &[
                "netns",
                "exec",
                &self.netns,
                IP_BIN,
                "addr",
                "add",
                &i_cidr,
                "dev",
                &self.inner_if,
            ],
            &[
                "netns",
                "exec",
                &self.netns,
                IP_BIN,
                "addr",
                "add",
                &t_cidr,
                "dev",
                "lo",
            ],
            &[
                "netns",
                "exec",
                &self.netns,
                IP_BIN,
                "addr",
                "add",
                &w_cidr,
                "dev",
                "lo",
            ],
            &[
                "netns",
                "exec",
                &self.netns,
                IP_BIN,
                "link",
                "set",
                "lo",
                "up",
            ],
            &["link", "set", &self.host_if, "up"],
            &[
                "netns",
                "exec",
                &self.netns,
                IP_BIN,
                "link",
                "set",
                &self.inner_if,
                "up",
            ],
            &[
                "netns",
                "exec",
                &self.netns,
                IP_BIN,
                "route",
                "add",
                "default",
                "via",
                host_ip,
                "dev",
                &self.inner_if,
            ],
            &[
                "route",
                "add",
                &t_cidr,
                "via",
                &self.inner_ip,
                "dev",
                &self.host_if,
            ],
            &[
                "route",
                "add",
                &w_cidr,
                "via",
                &self.inner_ip,
                "dev",
                &self.host_if,
            ],
        ];
        for args in steps {
            run_cmd(IP_BIN, args, None)?;
        }
        let guard_nft = outer_guard_rules(&self.guard_table, attempt_veth, &self.host_if);
        run_cmd(NFT_BIN, &["-f", "-"], Some(guard_nft.as_bytes()))?;
        Ok(())
    }

    fn spawn_responder(&mut self) -> Res<()> {
        let exe = std::env::current_exe().map_err(|_| Fail::Config("responder_exe_failed"))?;
        let cfg = ResponderConfig {
            correlation: self.netns.clone(),
            target_ipv4: TARGET_IPV4.to_owned(),
            wrong_ipv4: WRONG_IPV4.to_owned(),
            target_port: TARGET_PORT,
            wrong_port: WRONG_PORT,
        };
        let cfg_bytes =
            serde_json::to_vec(&cfg).map_err(|_| Fail::Config("responder_cfg_ser_failed"))?;
        let mut cmd = Command::new(IP_BIN);
        cmd.env_clear()
            .env("PATH", "/usr/sbin:/usr/bin:/sbin:/bin")
            .env("DW_DEV_NATIVE_ROLE", "responder")
            .args(["netns", "exec", &self.netns])
            .arg(&exe)
            .args([
                "--exact",
                "dev_host_native::dev_responder_child",
                "--ignored",
                "--nocapture",
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::null());
        let proc = ProbeProcess::spawn(
            cmd,
            "responder",
            &self.netns,
            Fail::Config("responder_spawn_failed"),
        )?;
        // Custody first: rollback must see this helper if anything below fails.
        let proc = self.child.insert(proc);
        proc.send_stdin(&cfg_bytes)?;
        proc.wait_for_event("RESPONDER_READY", Instant::now() + Duration::from_secs(3))
    }

    fn responder_network_absent(&self) -> bool {
        let route_empty = |cidr: String| {
            run_cmd(IP_BIN, &["route", "show", &cidr], None).is_ok_and(|s| s.trim().is_empty())
        };
        !Path::new(&format!("/run/netns/{}", self.netns)).exists()
            && !Path::new(&format!("/sys/class/net/{}", self.host_if)).exists()
            && route_empty(format!("{TARGET_IPV4}/32"))
            && route_empty(format!("{WRONG_IPV4}/32"))
    }

    pub(super) fn destroy(mut self) -> Res<()> {
        let mut child_ok = true;
        if let Some(mut ch) = self.child.take() {
            child_ok = ch.kill_and_reap().is_ok();
        }
        let _ = run_cmd(
            IP_BIN,
            &["route", "del", &format!("{TARGET_IPV4}/32")],
            None,
        );
        let _ = run_cmd(IP_BIN, &["route", "del", &format!("{WRONG_IPV4}/32")], None);
        let _ = run_cmd(IP_BIN, &["link", "del", &self.host_if], None);
        let _ = run_cmd(IP_BIN, &["netns", "del", &self.netns], None);
        // An unconfirmed helper retains the outer guard.
        if !child_ok || helper_disposal_unconfirmed() || !self.responder_network_absent() {
            eprintln!(
                "DW_DEV_TOPOLOGY_UNRESOLVED:netns={}:table={}",
                self.netns, self.guard_table
            );
            return Err(Fail::Unresolved("live_disposal_unconfirmed"));
        }
        let _ = run_cmd(
            NFT_BIN,
            &["delete", "table", "inet", &self.guard_table],
            None,
        );
        if nft_table_absent(&self.guard_table) {
            Ok(())
        } else {
            Err(Fail::Unresolved("live_disposal_unconfirmed"))
        }
    }
}

pub(super) fn probe_host_positive_control(ip: &str, port: u16) -> Res<()> {
    let addr = format!("{ip}:{port}")
        .parse()
        .map_err(|_| Fail::Config("positive_ctrl_addr_invalid"))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
        .map_err(|_| Fail::State("positive_control_connect_failed"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    let mut buf = [0u8; 4];
    stream
        .write_all(b"ping")
        .and_then(|()| stream.read_exact(&mut buf))
        .map_err(|_| Fail::State("positive_control_echo_failed"))?;
    if &buf != b"ping" {
        return Err(Fail::State("positive_control_echo_mismatch"));
    }
    Ok(())
}

pub(super) fn run_responder_server_from_stdin() {
    let mut raw = Vec::new();
    if std::io::stdin().take(4096).read_to_end(&mut raw).is_err() {
        return;
    }
    let Ok(cfg) = serde_json::from_slice::<ResponderConfig>(&raw) else {
        return;
    };
    let l1 = TcpListener::bind((cfg.target_ipv4.as_str(), cfg.target_port)).expect("bind target");
    let l2 = TcpListener::bind((cfg.wrong_ipv4.as_str(), cfg.target_port)).expect("bind wrong_ip");
    let l3 =
        TcpListener::bind((cfg.target_ipv4.as_str(), cfg.wrong_port)).expect("bind wrong_port");
    for l in [&l1, &l2, &l3] {
        let _ = l.set_nonblocking(true);
        let _ = l.as_raw_fd();
    }
    emit_event("responder", &cfg.correlation, "RESPONDER_READY");
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end {
        for listener in [&l1, &l2, &l3] {
            if let Ok((mut stream, _)) = listener.accept() {
                std::thread::spawn(move || {
                    let mut buf = [0u8; 64];
                    while let Ok(n) = stream.read(&mut buf) {
                        if n == 0 || stream.write_all(&buf[..n]).is_err() {
                            break;
                        }
                    }
                });
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn exchange_ping_pong(stream: &mut std::net::TcpStream) -> bool {
    let mut buf = [0u8; 4];
    stream.write_all(b"ping").is_ok() && stream.read_exact(&mut buf).is_ok() && &buf == b"ping"
}

fn ping_echo_loop(stream: &mut std::net::TcpStream, corr: &str, hold_ms: u64) -> i32 {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));
    emit_event("tcp_probe", corr, "CONNECTED");
    if !exchange_ping_pong(stream) {
        emit_event("tcp_probe", corr, "INITIAL_PING_FAILED");
        return 4;
    }
    emit_event("tcp_probe", corr, "PING_OK");
    if hold_ms == 0 {
        return 0;
    }
    let end = Instant::now() + Duration::from_millis(hold_ms);
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(40));
        if !exchange_ping_pong(stream) {
            emit_event("tcp_probe", corr, "NET_LOST");
            return 3;
        }
    }
    emit_event("tcp_probe", corr, "HELD_TO_END");
    0
}

pub(super) fn run_tcp_probe_from_stdin() -> i32 {
    let mut raw = Vec::new();
    if std::io::stdin().take(2048).read_to_end(&mut raw).is_err() {
        return 2;
    }
    let Ok(cfg) = serde_json::from_slice::<TcpProbeConfig>(&raw) else {
        return 2;
    };
    let Ok(addr) = format!("{}:{}", cfg.dst_ipv4, cfg.dst_port).parse() else {
        return 2;
    };
    let Ok(mut stream) =
        std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(cfg.timeout_ms))
    else {
        if cfg.hold_ms == 0 {
            emit_event("tcp_probe", &cfg.correlation, "ONCE_CONNECT_BLOCKED");
            return 1;
        }
        emit_event("tcp_probe", &cfg.correlation, "PERSIST_CONNECT_FAILED");
        return 4;
    };
    ping_echo_loop(&mut stream, &cfg.correlation, cfg.hold_ms)
}
