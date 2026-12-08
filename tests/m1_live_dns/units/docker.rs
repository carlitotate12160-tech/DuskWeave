use super::*;
use std::cell::RefCell;
use std::rc::Rc;

thread_local! {
    static SHARED_ROOT: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}
pub(super) fn root() -> PathBuf {
    if let Some(shared) = SHARED_ROOT.with(|slot| slot.borrow().clone()) {
        return shared;
    }
    let path = std::env::temp_dir().join(format!(
        "dw-docker-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap_or("test")
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}
/// Spawns a thread that reads and removes teardown records in the caller's directory.
pub(crate) fn spawn_sharing_records<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> std::thread::JoinHandle<T> {
    let records = root();
    std::thread::spawn(move || {
        SHARED_ROOT.with(|slot| *slot.borrow_mut() = Some(records));
        work()
    })
}
#[test]
fn a_sharing_thread_removes_the_container_its_caller_recorded() {
    let attempt = Uuid::new_v4();
    let record = record_path(attempt, false);
    std::fs::write(&record, "sha256:expected").unwrap();
    std::fs::write(record.with_extension("complete"), []).unwrap();
    let removed = spawn_sharing_records(move || {
        let gone = std::cell::Cell::new(false);
        command::inject(move |args, _| match args[0] {
            "ps" if gone.get() => Ok(String::new()),
            "ps" => Ok("present".into()),
            "inspect" => Ok(format!("id sha256:expected live-dns-20261030 {attempt}")),
            "rm" => {
                gone.set(true);
                Ok(String::new())
            }
            _ => unreachable!(),
        });
        remove(attempt, false, Instant::now() + Duration::from_millis(1000))
    })
    .join()
    .unwrap();
    assert_eq!(removed, Ok(()));
    assert!(!record.exists(), "the caller's teardown record is settled");
}
fn failed_create(result: Res<String>) -> Vec<String> {
    let calls = Rc::new(RefCell::new(Vec::new()));
    let recorded = calls.clone();
    command::inject(move |args, _| {
        recorded.borrow_mut().push(args[0].to_string());
        match args[0] {
            "ps" => Ok(String::new()),
            "create" => result.clone(),
            _ => Err(Fail::Unresolved("live_disposal_unconfirmed")),
        }
    });
    assert!(
        create(
            "sha256:expected",
            Uuid::from_u128(1),
            false,
            Instant::now() + Duration::from_millis(5000)
        )
        .is_err()
    );
    calls.borrow().clone()
}
#[test]
fn create_timeout_is_reconciled_instead_of_losing_teardown_responsibility() {
    let calls = failed_create(Err(Fail::Unresolved("live_host_metadata_unavailable")));
    assert_eq!(
        calls.iter().filter(|c| *c == "ps").count(),
        2,
        "a client timeout must reconcile the exact attempt even when one lookup is absent"
    );
}
#[test]
fn invalid_create_id_is_reconciled_before_returning_failure() {
    let calls = failed_create(Ok("invalid".into()));
    assert_eq!(
        calls.iter().filter(|c| *c == "ps").count(),
        2,
        "a malformed Docker ID must not bypass teardown"
    );
}
#[test]
fn attempt_label_alone_cannot_authorize_removing_a_collision() {
    std::fs::write(record_path(Uuid::from_u128(1), false), "sha256:expected").unwrap();
    let removed = Rc::new(RefCell::new(false));
    let called = removed.clone();
    command::inject(move |args, _| match args[0] {
        "ps" => Ok("present".into()),
        "inspect" => Ok(Uuid::from_u128(1).to_string()),
        "rm" => {
            *called.borrow_mut() = true;
            Ok(String::new())
        }
        _ => unreachable!(),
    });
    assert!(
        remove(
            Uuid::from_u128(1),
            false,
            Instant::now() + Duration::from_millis(1000)
        )
        .is_err()
    );
    assert!(
        !*removed.borrow(),
        "deployment label AND image must agree before removal"
    );
}

#[test]
fn names_generation_is_stable_and_distinct() {
    let u = Uuid::from_u128(0x42);
    let n = names(u);
    assert!(n[0].starts_with("dwcap"));
    assert!(n[1].starts_with("dwexp"));
    assert_ne!(n[0], n[1]);
}

#[test]
fn qualify_image_and_child_reaping() {
    let _ = qualify("sha256:test");

    let mut child = std::process::Command::new("/bin/sleep")
        .arg("5")
        .spawn()
        .unwrap();
    assert!(reap_child(
        &mut child,
        Instant::now() + Duration::from_millis(50)
    ));
}

pub(crate) fn simulate_absent_attempt(attempt: Uuid) {
    let permitted = names(attempt);
    command::inject(move |args, _| {
        assert_eq!(
            args.first(),
            Some(&"ps"),
            "fixture may only observe its absent containers"
        );
        assert!(
            permitted
                .iter()
                .any(|name| args.iter().any(|arg| arg.contains(name)))
        );
        Ok(String::new())
    });
}
