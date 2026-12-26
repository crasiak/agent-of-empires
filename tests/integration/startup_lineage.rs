//! Real entrypoint coverage for admission before default file logging.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serial_test::parallel;

fn command(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_aoe"));
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("DOCKER_CONFIG", home.join(".docker"))
        .env(
            "DOCKER_HOST",
            format!("unix://{}", home.join("no-docker.sock").display()),
        )
        .env("AOE_TMUX_SOCKET", home.join("tmux.sock"))
        .env("NO_COLOR", "1")
        .current_dir(home)
        .stdin(Stdio::null());
    command
}

fn app(home: &Path) -> PathBuf {
    home.join(".config")
        .join(agent_of_empires::session::APP_DIR_NAME_XDG)
}

fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    fn walk(root: &Path, path: &Path, out: &mut BTreeMap<PathBuf, Option<Vec<u8>>>) {
        for entry in fs::read_dir(path).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            let directory = entry.file_type().unwrap().is_dir();
            out.insert(
                path.strip_prefix(root).unwrap().to_owned(),
                if directory {
                    None
                } else {
                    Some(fs::read(&path).unwrap())
                },
            );
            if directory {
                walk(root, &path, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[parallel]
fn fresh_foreground_serve_admits_before_default_file_logging() {
    let home = tempfile::tempdir().unwrap();
    let app = app(home.path());
    let completion = command(home.path())
        .args(["completion", "bash"])
        .output()
        .unwrap();
    assert!(completion.status.success(), "{completion:?}");
    assert!(
        !app.exists(),
        "app-data-free completion must not initialize a store"
    );
    let port = super::common::pick_free_port();
    let stderr = home.path().join("child-stderr");
    let mut child = OwnedChild(
        command(home.path())
            .args([
                "serve",
                "--foreground",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
            ])
            .stdout(Stdio::null())
            .stderr(fs::File::create(&stderr).unwrap())
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            panic!(
                "fresh serve exited {status}: {}",
                fs::read_to_string(&stderr).unwrap()
            );
        }
        if std::net::TcpStream::connect((std::net::Ipv4Addr::LOCALHOST, port)).is_ok() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "fresh serve never listened: {}",
            fs::read_to_string(&stderr).unwrap()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        fs::read_to_string(app.join(".schema_lineage")).unwrap(),
        "lineage = \"crasiak-fork\"\n"
    );
    assert_eq!(
        fs::read_to_string(app.join(".schema_version"))
            .unwrap()
            .trim()
            .parse::<u32>()
            .unwrap(),
        agent_of_empires::migrations::current_schema_version()
    );
    assert!(app.join("debug.log").is_file());
}

#[test]
#[parallel]
fn unmarked_entrypoints_refuse_without_creating_or_appending_logs() {
    // Synthetic ambiguous inputs are not evidence of either published lineage.
    // A dir with no cursor at all is fresh even with seeded files; see lineage::admit.
    for cursor in [Some(0), Some(72), Some(79), Some(81)] {
        for serve in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let app = app(home.path());
            fs::create_dir_all(&app).unwrap();
            if let Some(cursor) = cursor {
                fs::write(app.join(".schema_version"), cursor.to_string()).unwrap();
            }
            fs::write(
                app.join("config.toml"),
                "[session]\nagent_status_hooks = false\n",
            )
            .unwrap();
            fs::write(app.join("native-store.bin"), b"opaque retained history").unwrap();
            // Include both creation and append hazards without treating a log as provenance.
            if cursor == Some(79) {
                fs::write(app.join("debug.log"), b"retained log\n").unwrap();
            }
            let before = snapshot(&app);
            let mut command = command(home.path());
            if serve {
                command.args(["serve", "--foreground", "--core-only"]);
            }
            let output =
                agent_of_empires::process::run_with_timeout(&mut command, Duration::from_secs(10))
                    .unwrap()
                    .expect("ambiguous startup did not refuse");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                !output.status.success(),
                "cursor {cursor:?}, serve {serve}: {output:?}"
            );
            assert!(
                error.contains("history cannot be identified"),
                "cursor {cursor:?}, serve {serve}: {error}"
            );
            assert_eq!(snapshot(&app), before, "cursor {cursor:?}, serve {serve}");
        }
    }
}
