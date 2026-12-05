//! Issue #78: an on-disk Agent or service upgrade keeps the running process identity,
//! while a real replacement, re-exec, cwd change or legacy path change is still refused.
use crewmoor::process::{self, Executable, Expected, Identity};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::symlink,
    path::Path,
    process::{Child, Command, Stdio},
};

const FIXTURE: &str = env!("CARGO_BIN_EXE_transport-fixture");

struct Held(Child);
impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Held {
    fn pid(&self) -> u32 {
        self.0.id()
    }
    fn ready(&mut self) {
        let mut byte = [0];
        self.0
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut byte)
            .unwrap();
        assert_eq!(&byte, b"R");
    }
    fn line(&mut self) {
        self.0.stdin.as_mut().unwrap().write_all(b"go\n").unwrap();
    }
}
fn directory() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("cmup")
        .tempdir_in("/tmp")
        .unwrap()
}
fn install(path: &Path) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::copy(FIXTURE, path).unwrap();
}
/// A parallel test's fork may briefly hold a just-copied file open for writing.
fn spawn(command: &mut Command, cwd: &Path) -> Held {
    command
        .env("CREWMOOR_TRANSPORT_HANDSHAKE", "1")
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut attempts = 0;
    loop {
        match command.spawn() {
            Err(error) if error.kind() == ErrorKind::ExecutableFileBusy && attempts < 100 => {
                attempts += 1;
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            child => return Held(child.unwrap()),
        }
    }
}
fn hold(program: &Path, cwd: &Path) -> Held {
    let mut held = spawn(Command::new(program).arg("hold"), cwd);
    held.ready();
    held
}
/// The recorded process survives the upgrade; only the legacy disk-path check refuses it.
fn assert_upgraded(recorded: &Identity, image: &Executable, cwd: &Path, path: &Path) {
    process::same(recorded).unwrap();
    process::same_as("worker(release) Agent", recorded).unwrap();
    process::verify_cwd(recorded, cwd).unwrap();
    let current = process::agent_identity(recorded.pid, Expected::Image(image), cwd).unwrap();
    assert!(recorded.same_process(&current));
    assert_ne!(current.executable, image.path);
    let mut adopted = Some(recorded.clone());
    assert!(process::remember(&mut adopted, Some(current)).unwrap());
    let legacy = process::agent_identity(recorded.pid, Expected::Path(path), cwd);
    let legacy = legacy.unwrap_err().to_string();
    assert!(legacy.contains("Agent executable changed"), "{legacy}");
}
fn launched(path: &Path, cwd: &Path) -> (Held, Executable, Identity) {
    let image = Executable::capture(path).unwrap();
    let held = hold(path, cwd);
    let pick = Expected::pick(Some(&image), path);
    let recorded = process::agent_identity(held.pid(), pick, cwd).unwrap();
    assert_eq!(recorded.image(), Some((image.dev, image.ino)));
    (held, image, recorded)
}

#[test]
fn antigravity_rename_to_old_and_later_unlink_keep_the_running_identity() {
    let root = directory();
    let bin = root.path().join("bin/agy");
    install(&bin);
    let (_agent, image, recorded) = launched(&bin, root.path());
    let old = root.path().join("bin/agy.1764900000000000000.old");
    fs::rename(&bin, &old).unwrap();
    install(&bin);
    assert_upgraded(&recorded, &image, root.path(), &bin);
    assert_eq!(process::identity(recorded.pid).unwrap().executable, old);
    fs::remove_file(&old).unwrap();
    assert_upgraded(&recorded, &image, root.path(), &bin);
    let snapshot = process::identity(recorded.pid).unwrap().executable;
    assert!(snapshot.to_string_lossy().ends_with(" (deleted)"));
}

#[test]
fn opencode_in_place_delete_and_reinstall_keeps_the_running_identity() {
    let root = directory();
    let bin = root.path().join("opencode-bin/opencode");
    install(&bin);
    let (_agent, image, recorded) = launched(&bin, root.path());
    fs::remove_file(&bin).unwrap();
    install(&bin);
    assert_upgraded(&recorded, &image, root.path(), &bin);
    let snapshot = process::identity(recorded.pid).unwrap().executable;
    assert_eq!(snapshot, Path::new(&format!("{} (deleted)", bin.display())));
}

#[test]
fn claude_version_symlink_switch_with_old_target_removed_keeps_the_identity() {
    let root = directory();
    let versions = root.path().join("share/claude/versions");
    install(&versions.join("2.1.0"));
    let link = root.path().join("bin/claude");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(versions.join("2.1.0"), &link).unwrap();
    let (_agent, image, recorded) = launched(&link, root.path());
    assert_eq!(image.path, versions.join("2.1.0"));
    install(&versions.join("2.2.0"));
    fs::remove_file(&link).unwrap();
    symlink(versions.join("2.2.0"), &link).unwrap();
    fs::remove_file(versions.join("2.1.0")).unwrap();
    assert_upgraded(&recorded, &image, root.path(), &link);
}

#[test]
fn codex_current_release_switch_with_old_release_removed_keeps_the_identity() {
    let root = directory();
    let releases = root.path().join("packages/standalone/releases");
    install(&releases.join("0.70.0/bin/codex"));
    let current = root.path().join("packages/standalone/current");
    symlink(releases.join("0.70.0"), &current).unwrap();
    let link = root.path().join("bin/codex");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    symlink(current.join("bin/codex"), &link).unwrap();
    let (_agent, image, recorded) = launched(&link, root.path());
    install(&releases.join("0.71.0/bin/codex"));
    fs::remove_file(&current).unwrap();
    symlink(releases.join("0.71.0"), &current).unwrap();
    fs::remove_dir_all(releases.join("0.70.0")).unwrap();
    assert_upgraded(&recorded, &image, root.path(), &link);
}

#[test]
fn herdr_hc_and_crewmoor_service_binaries_replaced_in_place_keep_the_server() {
    let root = directory();
    for name in ["herdr", "hc", "crewmoor"] {
        let bin = root.path().join("local/bin").join(name);
        install(&bin);
        let server = hold(&bin, root.path());
        let recorded = process::identity(server.pid()).unwrap();
        // An installer writes a new inode beside it and renames it over the old path.
        let staged = root.path().join("local/bin").join(format!(".{name}.new"));
        install(&staged);
        fs::rename(&staged, &bin).unwrap();
        process::same_as("host-server", &recorded).unwrap();
        process::verify_cwd_as("host-server", &recorded, root.path()).unwrap();
        // A record saved before #78 has no image and keeps the exact path rule.
        let mut legacy = recorded.clone();
        legacy.exe_dev = None;
        legacy.exe_ino = None;
        let error = process::same(&legacy).unwrap_err().to_string();
        assert!(
            error.contains("process changed; refusing operation"),
            "{error}"
        );
    }
}

#[test]
fn new_process_or_restarted_agent_is_refused_with_expected_and_actual_identity() {
    let root = directory();
    let bin = root.path().join("bin/agy");
    install(&bin);
    let (_first, image, recorded) = launched(&bin, root.path());
    let second = hold(&bin, root.path());
    let other =
        process::agent_identity(second.pid(), Expected::Image(&image), root.path()).unwrap();
    assert!(!recorded.same_process(&other));
    let mut adopted = Some(recorded.clone());
    let error = process::remember(&mut adopted, Some(other))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("Agent process replaced; refusing adoption"),
        "{error}"
    );
    assert!(
        error.contains(&format!("expected(pid={}", recorded.pid)),
        "{error}"
    );
    assert!(
        error.contains(&format!("actual(pid={}", second.pid())),
        "{error}"
    );
    let mut reused = recorded.clone();
    reused.start_ticks = "1".into();
    let error = process::same_as("host-server", &reused)
        .unwrap_err()
        .to_string();
    assert!(error.starts_with("host-server process changed; refusing operation"));
    assert!(error.contains("start_ticks=1,"), "{error}");
    assert!(error.contains("dev:ino="), "{error}");
    let fresh = directory();
    let moved = fresh.path().join("agy");
    install(&moved);
    let error = process::agent_identity(
        recorded.pid,
        Expected::Image(&Executable::capture(&moved).unwrap()),
        root.path(),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.starts_with("Agent executable changed: expected(dev:ino="),
        "{error}"
    );
}

#[test]
fn same_pid_exec_to_another_binary_is_refused() {
    let root = directory();
    let bin = root.path().join("bin/agy");
    install(&bin);
    let script = "read line; exec \"$0\" hold";
    let mut shell = spawn(
        Command::new("/bin/sh").args(["-c", script]).arg(&bin),
        root.path(),
    );
    let recorded = process::identity(shell.pid()).unwrap();
    shell.line();
    shell.ready();
    let actual = process::identity(shell.pid()).unwrap();
    assert_eq!(
        (actual.pid, &actual.start_ticks),
        (recorded.pid, &recorded.start_ticks)
    );
    assert_ne!(actual.image(), recorded.image());
    let error = process::same_as("worker(release) Agent", &recorded)
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("worker(release) Agent process changed"),
        "{error}"
    );
    assert!(
        error.contains(&actual.executable.display().to_string()),
        "{error}"
    );
}

#[test]
fn cwd_change_in_the_same_process_is_refused() {
    let root = directory();
    let elsewhere = directory();
    let script = "read line; cd \"$0\"; echo R; read more";
    let mut shell = spawn(
        Command::new("/bin/sh")
            .args(["-c", script])
            .arg(elsewhere.path()),
        root.path(),
    );
    let recorded = process::identity(shell.pid()).unwrap();
    process::verify_cwd(&recorded, root.path()).unwrap();
    shell.line();
    shell.ready();
    process::same(&recorded).unwrap();
    let error = process::verify_cwd_as("worker(dev) Agent", &recorded, root.path())
        .unwrap_err()
        .to_string();
    assert!(
        error.starts_with("worker(dev) Agent cwd changed: expected("),
        "{error}"
    );
}

#[test]
fn identity_comparison_rules_and_diagnostics() {
    let image = Identity {
        pid: 7,
        start_ticks: "9".into(),
        executable: "/bin/agy".into(),
        exe_dev: Some(1),
        exe_ino: Some(2),
    };
    let mut renamed = image.clone();
    renamed.executable = "/bin/agy.1.old".into();
    assert!(image.same_process(&renamed));
    let mut exec = image.clone();
    exec.exe_ino = Some(3);
    assert!(!image.same_process(&exec));
    let mut pid = image.clone();
    pid.pid = 8;
    assert!(!image.same_process(&pid));
    let mut legacy = image.clone();
    legacy.exe_dev = None;
    assert!(!legacy.same_process(&renamed));
    assert!(legacy.same_process(&image));
    assert_eq!(
        legacy.describe(),
        "pid=7, start_ticks=9, dev:ino=unknown, exe=/bin/agy"
    );
    let encoded = serde_json::to_value(&legacy).unwrap();
    assert!(encoded.get("exe_dev").is_none());
    let old: Identity =
        serde_json::from_str(r#"{"pid":7,"start_ticks":"9","executable":"/bin/agy"}"#).unwrap();
    assert_eq!(old.image(), None);
    let message = process::mismatch("opencode-server", &image, &exec);
    assert!(message.contains("expected(pid=7, start_ticks=9, dev:ino=1:2"));
    assert!(message.contains("actual(pid=7, start_ticks=9, dev:ino=1:3"));
    let gone = process::same_as(
        "host-server",
        &Identity {
            pid: u32::MAX,
            ..image
        },
    );
    assert!(
        gone.unwrap_err()
            .to_string()
            .contains("host-server process unavailable")
    );
}
