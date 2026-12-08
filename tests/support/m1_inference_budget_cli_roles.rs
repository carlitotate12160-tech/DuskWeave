//! Private fixture of the `m1_inference_budget_cli` target: the core-only
//! runtime login beside one fresh broker-only login, an explicit database
//! configuration per CLI child and the protected DSN-file lifetime. Role
//! setup only adds missing NOLOGIN groups and this fixture's own login; no
//! existing principal gains a grant. Callers hold db_support::db().

use crate::{budget, db_support, session_support};
use duskweave::m1_inference_budget::ReservationRequest;
use serde_json::{Value, json};
use std::process::{Command, Output};
use std::sync::OnceLock;

struct Broker {
    user: String,
    password: String,
}

/// The guarded writer's owner qualifier names every canonical sibling group,
/// which the schema-0011 fixture alone does not create.
fn broker() -> &'static Broker {
    static BROKER: OnceLock<Broker> = OnceLock::new();
    BROKER.get_or_init(|| {
        let mut admin = db_support::admin_client();
        admin
            .batch_execute(
                "DO $$ DECLARE g text; BEGIN FOREACH g IN ARRAY \
                 ARRAY['dw_m1_cognition','dw_m1_trajectory','dw_m1_terrain'] LOOP \
                 IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname=g) THEN \
                 EXECUTE format('CREATE ROLE %I NOLOGIN NOSUPERUSER NOBYPASSRLS', g); \
                 END IF; END LOOP; END $$",
            )
            .expect("sibling group setup");
        let row = admin
            .query_one(
                "SELECT 'dw_budget_cli_'||replace(gen_random_uuid()::text,'-',''), \
                 replace(gen_random_uuid()::text,'-','')",
                &[],
            )
            .expect("login identity");
        let (user, password): (String, String) = (row.get(0), row.get(1));
        admin
            .batch_execute(&format!(
                "CREATE ROLE {user} LOGIN PASSWORD '{password}' \
                 NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE; \
                 GRANT dw_m1_broker TO {user};"
            ))
            .expect("broker-only login setup");
        Broker { user, password }
    })
}

fn core_login() -> (String, String) {
    let runtime = db_support::dsn("DW_TEST_DATABASE_URL");
    let password = runtime.get_password().expect("runtime password").to_vec();
    (
        runtime.get_user().expect("runtime user").to_string(),
        String::from_utf8(password).expect("utf8 password"),
    )
}

fn dsn(user: &str, password: &str) -> String {
    session_support::member_dsn(user, password, session_support::db_port())
}

/// The broker-only login's role OID, as the ledger renders writer identity.
pub fn writer_oid() -> String {
    let oid: u32 = db_support::runtime_client()
        .query_one(
            "SELECT oid FROM pg_roles WHERE rolname=$1",
            &[&broker().user],
        )
        .expect("broker login oid")
        .get(0);
    oid.to_string()
}

/// Real membership, identity and restriction facts of both principals, plus
/// the owner boundary itself: core cannot execute the reservation function.
pub fn assert_separated(q: &ReservationRequest) {
    let (core_user, _) = core_login();
    let writer = broker();
    assert_ne!(core_user, writer.user);
    let mut core = db_support::runtime_client();
    let mut broker_client = dsn(&writer.user, &writer.password)
        .parse::<postgres::Config>()
        .expect("broker DSN")
        .connect(postgres::NoTls)
        .expect("broker-only connect");
    assert_principal(&mut core, &core_user, "dw_runtime", "dw_m1_broker", false);
    assert_principal(
        &mut broker_client,
        &writer.user,
        "dw_m1_broker",
        "dw_runtime",
        true,
    );
    let error = budget::sql(&mut core, "recover", &json!(q), budget::op(), &Value::Null)
        .expect_err("core must not execute the reservation function");
    assert_eq!(
        error.code().map(postgres::error::SqlState::code),
        Some("42501")
    );
}

fn assert_principal(
    client: &mut postgres::Client,
    user: &str,
    member: &str,
    stranger: &str,
    writes: bool,
) {
    let row = client
        .query_one(
            "SELECT session_user::text, pg_has_role(session_user,$1,'MEMBER'), \
             pg_has_role(session_user,$2,'MEMBER'), \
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
    assert_eq!(row.get::<_, String>(0), user, "session_user");
    assert!(row.get::<_, bool>(1), "{user} must be a member of {member}");
    assert!(
        !row.get::<_, bool>(2),
        "{user} must not be a member of {stranger}"
    );
    assert_eq!(row.get::<_, bool>(3), writes, "{user} reservation EXECUTE");
    assert!(
        !row.get::<_, bool>(4),
        "{user} holds a privileged attribute"
    );
    assert!(!row.get::<_, bool>(5), "{user} holds schema DDL");
}

/// Both streams, checked before either is echoed into an assertion message.
pub fn safe_text(out: &Output) -> String {
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    for sentinel in [
        core_login().1.as_str(),
        broker().password.as_str(),
        "password=",
        "postgres://",
        "postgresql://",
    ] {
        assert!(
            !text.contains(sentinel),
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
    let (core_user, core_password) = core_login();
    let writer = broker();
    Configuration {
        label: "env-local",
        mode: "env-local",
        core: ("DW_DATABASE_URL", dsn(&core_user, &core_password)),
        broker: (
            "DW_INFERENCE_BROKER_DATABASE_URL",
            dsn(&writer.user, &writer.password),
        ),
        conflicting: (
            "DW_INFERENCE_BROKER_DATABASE_URL_FILE",
            "/dw-synthetic-conflicting-source".into(),
        ),
        #[cfg(target_os = "linux")]
        _files: Vec::new(),
    }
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
