//! Owned local responder netns (`dwdevrsp`), narrow `/32` routes, outer guard, and exact cleanup.

use duskweave::{Fail, Res};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Child, Command, Stdio};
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
    pub target_ipv4: String,
    pub wrong_ipv4: String,
    pub target_port: u16,
    pub wrong_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TcpProbeConfig {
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
    child: Option<Child>,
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

impl ResponderTopology {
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
        if let Err(e) = topo
            .setup_netns_and_routes(&host_ip, &attempt_veth)
            .and_then(|()| topo.spawn_responder())
        {
            let _ = topo.destroy();
            return Err(e);
        }
        Ok(topo)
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

    fn wait_responder_ready(child: &mut std::process::Child) -> bool {
        let Some(stdout) = child.stdout.take() else {
            return false;
        };
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let ready =
                reader.read_line(&mut line).unwrap_or(0) > 0 && line.contains("RESPONDER_READY");
            let _ = tx.send(ready);
        });
        rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false)
    }

    fn spawn_responder(&mut self) -> Res<()> {
        let exe = std::env::current_exe().map_err(|_| Fail::Config("responder_exe_failed"))?;
        let cfg = ResponderConfig {
            target_ipv4: TARGET_IPV4.to_owned(),
            wrong_ipv4: WRONG_IPV4.to_owned(),
            target_port: TARGET_PORT,
            wrong_port: WRONG_PORT,
        };
        let cfg_bytes =
            serde_json::to_vec(&cfg).map_err(|_| Fail::Config("responder_cfg_ser_failed"))?;
        let mut child = Command::new(IP_BIN)
            .env_clear()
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
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Fail::Config("responder_spawn_failed"))?;
        write_opt_stdin(&mut child, Some(&cfg_bytes))?;
        if Self::wait_responder_ready(&mut child) {
            self.child = Some(child);
            return Ok(());
        }
        let _ = child.kill();
        let _ = child.wait();
        Err(Fail::Config("responder_ready_timeout"))
    }

    pub(super) fn destroy(mut self) -> Res<()> {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill();
            let _ = ch.wait();
        }
        let _ = run_cmd(
            IP_BIN,
            &["route", "del", &format!("{TARGET_IPV4}/32")],
            None,
        );
        let _ = run_cmd(IP_BIN, &["route", "del", &format!("{WRONG_IPV4}/32")], None);
        let _ = run_cmd(
            NFT_BIN,
            &["delete", "table", "inet", &self.guard_table],
            None,
        );
        let _ = run_cmd(IP_BIN, &["link", "del", &self.host_if], None);
        let _ = run_cmd(IP_BIN, &["netns", "del", &self.netns], None);
        let table_gone = nft_table_absent(&self.guard_table);
        let gone = !Path::new(&format!("/run/netns/{}", self.netns)).exists()
            && !Path::new(&format!("/sys/class/net/{}", self.host_if)).exists()
            && table_gone
            && run_cmd(
                IP_BIN,
                &["route", "show", &format!("{TARGET_IPV4}/32")],
                None,
            )
            .is_ok_and(|s| s.trim().is_empty())
            && run_cmd(
                IP_BIN,
                &["route", "show", &format!("{WRONG_IPV4}/32")],
                None,
            )
            .is_ok_and(|s| s.trim().is_empty());
        if gone {
            Ok(())
        } else {
            Err(Fail::Unresolved("live_disposal_unconfirmed"))
        }
    }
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
    println!("RESPONDER_READY");
    let _ = std::io::stdout().flush();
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
