//! Private fixture shared by the two `m1-inference-budget` CLI targets: the
//! bootstrap's core-only and broker-only logins, an explicit database
//! configuration per CLI child, a relay-port Broker variant and the protected
//! DSN-file lifetime. No login, group or grant is created here; a missing
//! bootstrap source fails the fixture, with no fallback to another login.
#![allow(dead_code)]

use crate::{budget, db_support, wait_db};
use duskweave::m1_inference_budget::ReservationRequest;
use postgres::{Client, NoTls};
use serde_json::{Value, json};
use std::process::{Command, Output};

const CORE: &str = "DW_TEST_DATABASE_URL";
const BROKER: &str = "DW_INFERENCE_BROKER_DATABASE_URL";
const OTHER_BROKER: &str = "DW_NATIVE_OTHER_BROKER_DATABASE_URL";

fn source(var: &str) -> String {
    std::env::var(var).unwrap_or_else(|_| panic!("{var} required"))
}

fn user(var: &str) -> String {
    db_support::dsn(var)
        .get_user()
        .expect("fixture login")
        .to_string()
}

/// A direct connection as the same Broker the CLI writer authenticates as.
pub fn writer_client() -> Client {
    db_support::dsn(BROKER)
        .connect(NoTls)
        .expect("bootstrap Broker connect")
}

/// The writer's role OID, as the ledger renders writer identity.
pub fn writer_oid() -> String {
    let oid: u32 = db_support::runtime_client()
        .query_one(
            "SELECT oid FROM pg_roles WHERE rolname=$1",
            &[&user(BROKER)],
        )
        .expect("writer oid")
        .get(0);
    oid.to_string()
}

pub fn broker_port() -> u16 {
    *db_support::dsn(BROKER)
        .get_ports()
        .first()
        .expect("Broker port")
}

/// Real membership, identity and restriction facts of both principals, plus
/// the owner boundary itself: core cannot execute the reservation function.
pub fn assert_separated(q: &ReservationRequest) {
    assert_ne!(user(CORE), user(BROKER));
    assert_principal(CORE, "dw_runtime", "dw_m1_broker", false);
    assert_principal(BROKER, "dw_m1_broker", "dw_runtime", true);
    let error = budget::sql(
        &mut db_support::runtime_client(),
        "recover",
        &json!(q),
        budget::op(),
        &Value::Null,
    )
    .expect_err("core must not execute the reservation function");
    assert_eq!(
        error.code().map(postgres::error::SqlState::code),
        Some("42501")
    );
}

/// The bootstrap's second broker-only login: valid, but a different identity.
pub fn other_broker_dsn() -> String {
    assert_ne!(user(OTHER_BROKER), user(BROKER));
    assert_ne!(user(OTHER_BROKER), user(CORE));
    assert_principal(OTHER_BROKER, "dw_m1_broker", "dw_runtime", true);
    source(OTHER_BROKER)
}

fn assert_principal(var: &str, member: &str, stranger: &str, writes: bool) {
    let row = db_support::dsn(var)
        .connect(NoTls)
        .expect("principal connect")
        .query_one(
            "SELECT session_user::text, current_database()::text, \
             pg_has_role(session_user,$1,'MEMBER'), pg_has_role(session_user,$2,'MEMBER'), \
             has_function_privilege(session_user,\
             'execution.inference_reservation(text,uuid,jsonb,jsonb)','EXECUTE'), \
             EXISTS(SELECT 1 FROM pg_roles r WHERE pg_has_role(session_user,r.oid,'MEMBER') \
             AND (r.rolsuper OR r.rolbypassrls OR r.rolcreaterole OR r.rolcreatedb)), \
             EXISTS(SELECT 1 FROM pg_namespace n WHERE n.nspname IN \
             ('mission','trajectory','execution') \
             AND has_schema_privilege(session_user,n.oid,'CREATE'))",
            &[&member, &stranger],
        )
        .expect("principal facts");
    assert_eq!(row.get::<_, String>(0), user(var), "session_user");
    let database = db_support::dsn(CORE);
    assert_eq!(Some(row.get::<_, &str>(1)), database.get_dbname(), "{var}");
    assert!(row.get::<_, bool>(2), "{var} must be a member of {member}");
    assert!(!row.get::<_, bool>(3), "{var} must not be in {stranger}");
    assert_eq!(row.get::<_, bool>(4), writes, "{var} reservation EXECUTE");
    assert!(!row.get::<_, bool>(5), "{var} holds a privileged attribute");
    assert!(!row.get::<_, bool>(6), "{var} holds schema DDL");
}

/// Both streams, checked before either is echoed into an assertion message.
pub fn safe_text(out: &Output) -> String {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for sentinel in ["password=", "postgres://", "postgresql://"] {
        assert!(!text.contains(sentinel), "DSN material in CLI output");
    }
    for var in [CORE, BROKER, OTHER_BROKER] {
        let config = db_support::dsn(var);
        let password = String::from_utf8_lossy(config.get_password().expect("fixture password"));
        assert!(
            !text.contains(password.as_ref()),
            "credential material in CLI output"
        );
    }
    text
}

/// One database selector: environment variable name and its value.
pub type Selector = (&'static str, String);

/// A supported configuration source for both owners. `conflicting` is the
/// Broker selector of the other source, which must not coexist with `broker`.
pub struct Configuration {
    pub label: &'static str,
    mode: &'static str,
    pub core: Selector,
    pub broker: Selector,
    pub conflicting: Selector,
    #[cfg(target_os = "linux")]
    _files: Vec<DsnFile>,
}

impl Configuration {
    /// A CLI child with no inherited configuration: only these selectors.
    pub fn command(&self, args: &[String], selectors: &[&Selector]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_duskweave"));
        cmd.env_clear();
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
        if let Some(profile) = std::env::var_os("LLVM_PROFILE_FILE") {
            cmd.env("LLVM_PROFILE_FILE", profile);
        }
        cmd.env("DW_DATABASE_CONFIG_MODE", self.mode);
        for (name, value) in selectors {
            cmd.env(name, value);
        }
        cmd.args(args);
        cmd
    }

    /// The correct arrangement: core login as core, broker login as Broker.
    pub fn separated(&self, args: &[String]) -> Command {
        self.command(args, &[&self.core, &self.broker])
    }
}

pub fn env_local() -> Configuration {
    Configuration {
        label: "env-local",
        mode: "env-local",
        core: ("DW_DATABASE_URL", source(CORE)),
        broker: (BROKER, source(BROKER)),
        conflicting: (
            "DW_INFERENCE_BROKER_DATABASE_URL_FILE",
            "/dw-synthetic-conflicting-source".into(),
        ),
        #[cfg(target_os = "linux")]
        _files: Vec::new(),
    }
}

/// Core stays direct; only the Broker session crosses the test relay, with
/// the same principal, password, host and database.
pub fn relayed(port: u16) -> Configuration {
    let broker = db_support::dsn(BROKER);
    assert_eq!(
        broker.get_hosts(),
        [postgres::config::Host::Tcp("127.0.0.1".into())],
        "the relay preserves the loopback Broker host"
    );
    let mut config = env_local();
    config.broker.1 = wait_db::relay_dsn(&broker, port);
    config
}

/// Every configuration source the platform supports.
pub fn configurations() -> Vec<Configuration> {
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut sources = vec![env_local()];
    #[cfg(target_os = "linux")]
    sources.push(protected_files());
    sources
}

#[cfg(target_os = "linux")]
fn protected_files() -> Configuration {
    let env = env_local();
    let core = DsnFile::new(&env.core.1);
    let writer = DsnFile::new(&env.broker.1);
    Configuration {
        label: "protected-file",
        mode: "file",
        core: ("DW_DATABASE_URL_FILE", core.path()),
        broker: ("DW_INFERENCE_BROKER_DATABASE_URL_FILE", writer.path()),
        conflicting: env.broker,
        _files: vec![core, writer],
    }
}

/// Owner-only DSN file inside its own 0700 directory, removed on drop.
#[cfg(target_os = "linux")]
struct DsnFile(std::path::PathBuf);

#[cfg(target_os = "linux")]
impl DsnFile {
    fn new(dsn: &str) -> Self {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir()
            .canonicalize()
            .expect("temp dir")
            .join(format!(
                "dw-budget-cli-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .expect("private DSN directory");
        let file = Self(dir.join("source"));
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file.0)
            .and_then(|mut f| f.write_all(dsn.as_bytes()))
            .expect("private DSN file");
        file
    }

    fn path(&self) -> String {
        self.0.to_str().expect("utf8 path").to_string()
    }
}

#[cfg(target_os = "linux")]
impl Drop for DsnFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}
