//! `fpkg server` against a stand-in for the `docker` CLI: a shell script first in `PATH`
//! that records how it is called (arguments, the variables of the compose file, the
//! override on standard input) and answers from files, so that what fpkg asks of Docker is
//! checked without Docker. The real runs against Docker are not part of the tests.
#![cfg(unix)]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Output;

use super::{Env, code, json, ok, read, text};

/// The stand-in. Its state is in `$FAKE_DOCKER`: `containers` and `networks` hold the ids
/// `ps` and `network ls` print, `container.json` and `network.json` what `inspect` prints,
/// `volumes` what `volume ls` prints, `log` what `logs` prints, `compose-exit` the exit
/// code of `compose`, `context` the endpoint of the context. `compose ... up` puts
/// `up.container.json` and `up.network.json` in place; `rm` and `network rm` take them
/// away. Every call is appended to `calls`, one per line.
const FAKE_DOCKER: &str = r#"#!/bin/sh
d="$FAKE_DOCKER"
echo "$*" >> "$d/calls"
case "$1" in
  ps)
    cat "$d/containers" 2>/dev/null || true ;;
  network)
    case "$2" in
      ls) cat "$d/networks" 2>/dev/null || true ;;
      rm) rm -f "$d/networks" "$d/network.json" ;;
    esac ;;
  inspect)
    case "$3" in
      container) cat "$d/container.json" 2>/dev/null || echo '[]' ;;
      network) cat "$d/network.json" 2>/dev/null || echo '[]' ;;
    esac ;;
  volume)
    case "$2" in
      ls) cat "$d/volumes" 2>/dev/null || true ;;
      rm) rm -f "$d/volumes" ;;
    esac ;;
  stop) ;;
  rm) rm -f "$d/containers" "$d/container.json" ;;
  logs) cat "$d/log" 2>/dev/null || true ;;
  context) cat "$d/context" 2>/dev/null || echo "unix:///var/run/docker.sock" ;;
  compose)
    cat > "$d/override.yml"
    {
      for v in FLUX_PROJECT FLUX_PROJECT_PATH FLUX_SCHEMA FLUX_SCHEMA_PATH FLUX_PORT FLUX_ENV FLUX_MAP FLUX_WORKSHOP_COLLECTION COMPOSE_PROFILES FLUX_UID; do
        eval "set=\${$v+x}; value=\${$v}"
        if [ -n "$set" ]; then echo "$v=$value"; else echo "$v unset"; fi
      done
    } > "$d/compose-env"
    pwd > "$d/compose-cwd"
    code=$(cat "$d/compose-exit" 2>/dev/null || echo 0)
    if [ "$code" != 0 ]; then echo "compose failed" >&2; exit "$code"; fi
    case "$*" in
      *" up -d"*)
        cp "$d/up.container.json" "$d/container.json" 2>/dev/null && echo c1 > "$d/containers"
        cp "$d/up.network.json" "$d/network.json" 2>/dev/null && echo n1 > "$d/networks"
        ;;
    esac ;;
  *) echo "fake docker: unknown command $1" >&2; exit 64 ;;
esac
"#;

/// A gamemode project `rp` with `packages/flux` linked to a flux checkout that has a
/// compose file, and `packages/gmsv_file` linked to a checkout next to it.
struct Setup {
    env: Env,
    fake: PathBuf,
    bin: PathBuf,
    project: PathBuf,
    flux: PathBuf,
}

impl Setup {
    fn new() -> Setup {
        let env = Env::new();
        let fake = env.root.join("fake");
        let bin = env.root.join("bin");
        std::fs::create_dir_all(&fake).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let docker = bin.join("docker");
        std::fs::write(&docker, FAKE_DOCKER).unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();

        let flux = env.root.join("flux-ce");
        std::fs::create_dir_all(&flux).unwrap();
        std::fs::write(flux.join("packagespec.lua"), "Package:describe(function(s)\n  s.id = 'flux'\n  s.name = 'Flux'\n  s.version = '0.9.0'\nend)\n").unwrap();
        std::fs::write(flux.join("docker-compose.yml"), "services: {}\n").unwrap();
        let gmsv = env.root.join("gmsv_file");
        std::fs::create_dir_all(&gmsv).unwrap();

        let project = env.root.join("rp");
        std::fs::create_dir_all(project.join("packages")).unwrap();
        std::fs::write(
            project.join("rp.txt"),
            "\"rp\"\n{\n\t\"base\" \"base\"\n}\n",
        )
        .unwrap();
        std::fs::write(
            project.join("packagespec.lua"),
            "Package:describe(function(s)\n  s.name = 'RP'\n  s.version = '0.1.0'\n  s.depends 'flux'\nend)\n",
        )
        .unwrap();
        symlink("../../flux-ce", project.join("packages/flux")).unwrap();
        symlink("../../gmsv_file", project.join("packages/gmsv_file")).unwrap();
        Setup {
            env,
            fake,
            bin,
            project,
            flux,
        }
    }

    fn path(&self) -> String {
        format!(
            "{}:{}",
            self.bin.display(),
            std::env::var("PATH").unwrap_or_default()
        )
    }

    /// fpkg in the project, with the stand-in first in `PATH`.
    fn fpkg(&self, args: &[&str]) -> Output {
        self.fpkg_vars(args, &[])
    }

    fn fpkg_vars(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
        let path = self.path();
        let fake = self.fake.display().to_string();
        let mut all: Vec<(&str, &str)> = vec![
            ("PATH", &path),
            ("FAKE_DOCKER", &fake),
            ("COMPOSE_PROFILES", "postgres"),
            ("FLUX_MAP", "from_the_shell"),
            ("FLUX_UID", "1234"),
        ];
        all.extend_from_slice(vars);
        self.env.run_in(&self.project, args, &all, None)
    }

    fn put(&self, name: &str, content: &str) {
        std::fs::write(self.fake.join(name), content).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.fake.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn clear_calls(&self) {
        let _ = std::fs::remove_file(self.fake.join("calls"));
    }

    fn fake_file(&self, name: &str) -> String {
        read(&self.fake.join(name))
    }

    /// What `up` makes `inspect` print: the server container with fpkg's labels for
    /// `project`, running or not, and the network with the project label.
    fn will_start(&self, project: &Path, running: bool) {
        self.put(
            "up.container.json",
            &serde_json::json!([{
                "Id": "c1",
                "State": { "Running": running, "Status": if running { "running" } else { "exited" }, "StartedAt": "2026-12-03T11:40:12.5Z" },
                "Config": { "Labels": {
                    "com.docker.compose.project": "fpkg-rp",
                    "com.docker.compose.service": "flux",
                    "dev.fluxpkg.project": project.display().to_string(),
                    "dev.fluxpkg.db": "sqlite"
                } },
                "HostConfig": { "PortBindings": { "27015/udp": [{ "HostPort": "27115" }] } }
            }])
            .to_string(),
        );
        self.put(
            "up.network.json",
            &serde_json::json!([{
                "Id": "n1",
                "Labels": { "com.docker.compose.project": "fpkg-rp", "dev.fluxpkg.project": project.display().to_string() }
            }])
            .to_string(),
        );
    }

    /// A stack that is up already, as `up` would leave it.
    fn running(&self, project: &Path) {
        self.will_start(project, true);
        std::fs::copy(
            self.fake.join("up.container.json"),
            self.fake.join("container.json"),
        )
        .unwrap();
        std::fs::copy(
            self.fake.join("up.network.json"),
            self.fake.join("network.json"),
        )
        .unwrap();
        self.put("containers", "c1\n");
        self.put("networks", "n1\n");
    }
}

const BOOTED: &str = "Starting the \"rp\" project in the development environment, database adapter: sqlite\r\n\x1b[38;2;0;255;100mBoot complete in 1.5 second(s)\x1b[39m\r\nlua_shared: development (FLUX_ENV)\r\n";

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn up_starts_the_project_with_its_packages_and_reports() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    let o = ok(s.fpkg(&["server", "up"]));
    assert_eq!(
        stdout(&o),
        "Starting the \"rp\" project in the development environment, database adapter: sqlite\nBoot complete in 1.5 second(s)\n\nNo Lua errors or lua_shared warnings.\n"
    );
    assert!(
        stderr(&o).contains("Starting fpkg-rp (rp on sqlite, development, port 27115)"),
        "{}",
        text(&o)
    );
    assert!(root.join("config").is_dir(), "the mount point is created");

    let flux = s.flux.canonicalize().unwrap();
    let calls = s.calls();
    let compose = calls
        .iter()
        .find(|c| c.starts_with("compose "))
        .expect("compose was called");
    assert_eq!(
        compose,
        &format!(
            "compose --progress quiet -p fpkg-rp --project-directory {f} -f {f}/docker-compose.yml -f - up -d",
            f = flux.display()
        )
    );
    assert_eq!(
        s.fake_file("compose-cwd").trim(),
        flux.display().to_string()
    );
    let gmsv = s.env.root.join("gmsv_file");
    assert_eq!(
        s.fake_file("override.yml"),
        format!(
            "services:\n  flux:\n    labels:\n      dev.fluxpkg.project: \"{r}\"\n      dev.fluxpkg.flux: \"{f}\"\n      dev.fluxpkg.db: \"sqlite\"\n    volumes:\n      - sqlite:/home/steam/sqlite\n      - type: bind\n        source: \"{g}\"\n        target: \"/home/steam/flux_server/garrysmod/gamemodes/rp/packages/gmsv_file\"\nnetworks:\n  default:\n    labels:\n      dev.fluxpkg.project: \"{r}\"\nvolumes:\n  sqlite:\n",
            r = root.display(),
            f = flux.display(),
            g = gmsv.display()
        )
    );
    assert_eq!(
        s.fake_file("compose-env"),
        format!(
            "FLUX_PROJECT=rp\nFLUX_PROJECT_PATH={r}\nFLUX_SCHEMA=rp\nFLUX_SCHEMA_PATH={r}\nFLUX_PORT=27115\nFLUX_ENV=development\nFLUX_MAP unset\nFLUX_WORKSHOP_COLLECTION unset\nCOMPOSE_PROFILES unset\nFLUX_UID=1234\n",
            r = root.display()
        ),
        "fpkg's settings replace the shell's FLUX_ variables, COMPOSE_PROFILES is dropped, the rest passes"
    );
    assert!(
        calls
            .iter()
            .any(|c| c == "logs -f --since 2026-12-03T11:40:12.5Z c1"),
        "{calls:?}"
    );

    let j = json(&ok(s.fpkg(&["--json", "server", "errors"])));
    assert_eq!(j["stack"], "fpkg-rp");
    assert_eq!(j["report"]["errors"], 0);
}

#[test]
fn settings_from_flags_configuration_and_environment() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    std::fs::create_dir_all(root.join(".fpkg")).unwrap();
    std::fs::write(
        root.join(".fpkg/config.toml"),
        "[server]\nstack = \"from-config\"\nmap = \"rp_city24_v2\"\nworkshop_collection = 1683881254\ndb = \"mariadb\"\n",
    )
    .unwrap();
    ok(s.fpkg_vars(
        &["server", "up", "--port", "27125"],
        &[("FPKG_SERVER_ENV", "test")],
    ));
    let compose = s
        .calls()
        .into_iter()
        .find(|c| c.starts_with("compose "))
        .unwrap();
    assert!(
        compose.contains(" -p from-config ") && compose.ends_with(" -f - --profile mariadb up -d"),
        "{compose}"
    );
    let env = s.fake_file("compose-env");
    for want in [
        "FLUX_PORT=27125",
        "FLUX_ENV=test",
        "FLUX_MAP=rp_city24_v2",
        "FLUX_WORKSHOP_COLLECTION=1683881254",
    ] {
        assert!(env.lines().any(|l| l == want), "{want} in\n{env}");
    }
    assert!(
        s.fake_file("override.yml")
            .contains("dev.fluxpkg.db: \"mariadb\"")
    );

    s.clear_calls();
    ok(s.fpkg_vars(
        &[
            "--env",
            "production",
            "server",
            "up",
            "--stack",
            "flux-fpkgdev",
            "--db",
            "sqlite",
            "--workshop-collection",
            "",
            "--map",
            "gm_flatgrass",
        ],
        &[("FPKG_SERVER_PORT", "27126")],
    ));
    let compose = s
        .calls()
        .into_iter()
        .find(|c| c.starts_with("compose "))
        .unwrap();
    assert!(
        compose.contains(" -p flux-fpkgdev ") && compose.ends_with(" -f - up -d"),
        "{compose}"
    );
    let env = s.fake_file("compose-env");
    for want in [
        "FLUX_PORT=27126",
        "FLUX_ENV=production",
        "FLUX_MAP=gm_flatgrass",
        "FLUX_WORKSHOP_COLLECTION=",
    ] {
        assert!(env.lines().any(|l| l == want), "{want} in\n{env}");
    }
    code(
        s.fpkg_vars(&["server", "up"], &[("FPKG_SERVER_DB", "pg")]),
        2,
    );
    code(s.fpkg(&["server", "up", "--stack", "Upper"]), 2);
}

#[test]
fn errors_warnings_and_a_boot_that_failed_exit_1() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    s.will_start(&root, true);
    s.put(
        "log",
        &format!(
            "{BOOTED}[ERROR] lua_run:1: boom\r\n  1. error - [C]:-1\r\n\r\nlua_shared: x.lua: deprecated\r\n"
        ),
    );
    let o = code(s.fpkg(&["server", "up"]), 1);
    assert!(
        stdout(&o).ends_with(
            "\n1 Lua error(s), 1 lua_shared warning(s):\n\n[ERROR] lua_run:1: boom\n  1. error - [C]:-1\n\nlua_shared: x.lua: deprecated\n"
        ),
        "{}",
        text(&o)
    );
    let o = code(s.fpkg(&["server", "errors"]), 1);
    assert!(stdout(&o).starts_with("1 Lua error(s), 1 lua_shared warning(s):\n"));

    s.will_start(&root, false);
    s.put(
        "log",
        "Starting the \"rp\" project\r\nSegmentation fault\r\n",
    );
    let o = code(s.fpkg(&["server", "up", "--timeout", "5"]), 1);
    assert_eq!(
        stdout(&o),
        "Starting the \"rp\" project\nFlux did not boot: the server stopped. The last lines of the log:\nStarting the \"rp\" project\nSegmentation fault\n\nNo Lua errors or lua_shared warnings.\n"
    );
    let j = json(&code(s.fpkg(&["--json", "server", "wait"]), 1));
    assert_eq!(j["boot"]["booted"], false);
    assert_eq!(j["boot"]["reason"], "the server stopped");
}

#[test]
fn check_removes_the_stack_even_when_compose_fails() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    ok(s.fpkg(&["server", "check"]));
    let calls = s.calls();
    let tail: Vec<&str> = calls
        .iter()
        .map(String::as_str)
        .skip_while(|c| !c.starts_with("logs "))
        .filter(|c| c.starts_with("stop") || c.starts_with("rm") || c.starts_with("network rm"))
        .collect();
    assert_eq!(tail, ["stop c1", "rm -f c1", "network rm n1"]);
    assert!(!s.fake.join("containers").exists());

    s.clear_calls();
    s.put("compose-exit", "1");
    s.running(&root);
    let o = code(s.fpkg(&["server", "check"]), 1);
    assert!(
        stderr(&o).contains("docker compose up failed (exit 1)"),
        "{}",
        text(&o)
    );
    assert!(
        !s.fake.join("containers").exists(),
        "what the first run left was removed before up, and nothing after"
    );
}

#[test]
fn a_stack_fpkg_did_not_start_is_left_alone() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    s.running(&root);
    let by_hand = s
        .fake_file("container.json")
        .replace("\"dev.fluxpkg.project\"", "\"x.other\"");
    s.put("container.json", &by_hand);
    let network = s
        .fake_file("network.json")
        .replace("\"dev.fluxpkg.project\"", "\"x.other\"");
    s.put("network.json", &network);
    s.clear_calls();
    for args in [
        vec!["server", "up"],
        vec!["server", "check"],
        vec!["server", "down"],
        vec!["server", "console", "status"],
    ] {
        let o = code(s.fpkg(&args), 2);
        assert!(
            stderr(&o).contains("was not started by fpkg server"),
            "{args:?}: {}",
            text(&o)
        );
    }
    let calls = s.calls();
    assert!(
        calls.iter().all(|c| !c.starts_with("compose")
            && !c.starts_with("stop")
            && !c.starts_with("rm")
            && !c.starts_with("network rm")),
        "{calls:?}"
    );
    s.put("log", BOOTED);
    ok(s.fpkg(&["server", "errors"]));
    ok(s.fpkg(&["server", "logs"]));

    let other = s.env.root.join("elsewhere");
    s.running(&other);
    let o = code(s.fpkg(&["server", "up"]), 2);
    assert!(
        stderr(&o).contains(&format!("the stack fpkg-rp runs {}", other.display())),
        "{}",
        text(&o)
    );
    let o = ok(s.fpkg(&["server", "down"]));
    assert!(
        stderr(&o).contains("Removed fpkg-rp (1 container, 1 network)"),
        "{}",
        text(&o)
    );
}

#[test]
fn down_removes_containers_networks_and_volumes() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    s.running(&root);
    s.put("volumes", "fpkg-rp_sqlite\nfpkg-rp_data\n");
    s.clear_calls();
    let o = ok(s.fpkg(&["server", "down", "--volumes"]));
    assert!(
        stderr(&o).contains("Removed fpkg-rp (1 container, 1 network, 2 volumes)"),
        "{}",
        text(&o)
    );
    let removing: Vec<String> = s
        .calls()
        .into_iter()
        .filter(|c| !c.starts_with("ps") && !c.starts_with("inspect") && !c.contains(" ls "))
        .collect();
    assert_eq!(
        removing,
        [
            "stop c1",
            "rm -f -v c1",
            "network rm n1",
            "volume rm fpkg-rp_sqlite fpkg-rp_data"
        ]
    );
    assert!(
        s.calls()
            .iter()
            .any(|c| c == "volume ls -q --filter label=com.docker.compose.project=fpkg-rp")
    );
    let o = ok(s.fpkg(&["server", "down"]));
    assert!(stderr(&o).contains("the stack fpkg-rp has nothing to remove"));
}

#[test]
fn reading_commands_need_a_stack_that_is_up() {
    let s = Setup::new();
    for args in [
        vec!["server", "errors"],
        vec!["server", "wait"],
        vec!["server", "logs"],
        vec!["server", "console", "status"],
    ] {
        let o = code(s.fpkg(&args), 1);
        assert!(
            stderr(&o).contains("the stack fpkg-rp is not up"),
            "{args:?}: {}",
            text(&o)
        );
    }
    let root = s.project.canonicalize().unwrap();
    s.running(&root);
    let stopped = s
        .fake_file("container.json")
        .replace("\"Running\":true", "\"Running\":false");
    s.put("container.json", &stopped);
    let o = code(s.fpkg(&["server", "console", "status"]), 1);
    assert!(stderr(&o).contains("is not running"), "{}", text(&o));
    s.put("context", "tcp://example:2375\n");
    s.running(&root);
    let o = code(s.fpkg(&["server", "console", "status"]), 2);
    assert!(
        stderr(&o).contains(
            "needs a Docker daemon on a Unix socket, and the endpoint is \"tcp://example:2375\""
        ),
        "{}",
        text(&o)
    );
    code(s.fpkg(&["server", "console", "  "]), 2);
}

#[test]
fn logs_lose_their_escapes() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    s.running(&root);
    s.put(
        "log",
        "\x1b[38;2;0;255;100mBoot\x1b[39m\r\nline two\r\nno end",
    );
    let o = ok(s.fpkg(&["server", "logs", "-f", "--tail", "5"]));
    assert_eq!(stdout(&o), "Boot\nline two\nno end\n");
    assert!(
        s.calls()
            .iter()
            .any(|c| c == "logs --since 2026-12-03T11:40:12.5Z -f --tail 5 c1"),
        "{:?}",
        s.calls()
    );
}

#[test]
fn where_flux_comes_from() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    s.will_start(&root, true);
    s.put("log", BOOTED);

    let other = s.env.root.join("worktree");
    std::fs::create_dir_all(&other).unwrap();
    let o = code(s.fpkg(&["server", "up", "--flux", "../worktree"]), 2);
    assert!(
        stderr(&o).contains("there is no docker-compose.yml in it"),
        "{}",
        text(&o)
    );
    std::fs::write(other.join("docker-compose.yml"), "services: {}\n").unwrap();
    std::fs::write(other.join("docker-compose.override.yml"), "services: {}\n").unwrap();
    ok(s.fpkg(&["server", "up", "--flux", "../worktree"]));
    let compose = s
        .calls()
        .into_iter()
        .find(|c| c.starts_with("compose "))
        .unwrap();
    let w = other.canonicalize().unwrap();
    assert!(
        compose.contains(&format!(
            "--project-directory {w} -f {w}/docker-compose.yml -f {w}/docker-compose.override.yml -f -",
            w = w.display()
        )),
        "{compose}"
    );

    std::fs::remove_file(root.join("packages/flux")).unwrap();
    let o = code(s.fpkg(&["server", "up"]), 2);
    assert!(
        stderr(&o).contains("there is no packages/flux of"),
        "{}",
        text(&o)
    );
    symlink("../../nowhere", root.join("packages/flux")).unwrap();
    let o = code(s.fpkg(&["server", "up"]), 2);
    assert!(
        stderr(&o).contains("links to ../../nowhere, which does not exist"),
        "{}",
        text(&o)
    );
    std::fs::remove_file(root.join("packages/flux")).unwrap();
    let installed = root.join("packages/flux");
    std::fs::create_dir_all(&installed).unwrap();
    std::fs::write(installed.join("packagespec.lua"), "").unwrap();
    std::fs::write(
        installed.join(".fpkg.toml"),
        "id = \"flux\"\nversion = \"0.9.0\"\nregistry = \"https://fluxpkg.dev/\"\nsha256 = \"\"\ntree_sha256 = \"\"\ninstalled_at = \"\"\n",
    )
    .unwrap();
    let o = code(s.fpkg(&["server", "up"]), 2);
    assert!(
        stderr(&o).contains(
            "is flux 0.9.0 installed from https://fluxpkg.dev/, which has no docker-compose.yml"
        ),
        "{}",
        text(&o)
    );

    std::fs::remove_file(root.join("packages/gmsv_file")).unwrap();
    symlink("../../gone", root.join("packages/gmsv_file")).unwrap();
    let o = code(s.fpkg(&["server", "up", "--flux", "../flux-ce"]), 2);
    assert!(stderr(&o).contains("packages/gmsv_file of"), "{}", text(&o));
}

#[test]
fn projects_and_places() {
    let s = Setup::new();
    let path = s.path();
    let fake = s.fake.display().to_string();
    let vars = [("PATH", path.as_str()), ("FAKE_DOCKER", fake.as_str())];
    let o = code(s.env.run_in(&s.flux, &["server", "up"], &vars, None), 2);
    assert!(
        stderr(&o).contains("is not a gamemode project"),
        "{}",
        text(&o)
    );

    let outside = s.env.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let o = code(
        s.env.run_in(&outside, &["server", "errors"], &vars, None),
        2,
    );
    assert!(stderr(&o).contains("--stack"), "{}", text(&o));
    let root = s.project.canonicalize().unwrap();
    s.running(&root);
    s.put("log", BOOTED);
    ok(s.env.run_in(
        &outside,
        &["server", "errors", "--stack", "fpkg-rp"],
        &vars,
        None,
    ));
    let project = s.project.display().to_string();
    ok(s.env.run_in(
        &outside,
        &["--project", &project, "server", "errors"],
        &vars,
        None,
    ));

    let empty = s.env.root.join("empty-bin");
    std::fs::create_dir_all(&empty).unwrap();
    let o = code(
        s.env.run_in(
            &s.project,
            &["server", "errors"],
            &[("PATH", empty.to_str().unwrap())],
            None,
        ),
        1,
    );
    assert!(
        stderr(&o).contains("docker is not installed"),
        "{}",
        text(&o)
    );
}

#[test]
fn list_and_build() {
    let s = Setup::new();
    let root = s.project.canonicalize().unwrap();
    let o = ok(s.fpkg(&["server", "list"]));
    assert!(stderr(&o).contains("no stacks started by fpkg server"));
    s.running(&root);
    let o = ok(s.fpkg(&["server", "list"]));
    assert_eq!(
        stdout(&o),
        format!(
            "STACK    STATE    PORT   DB      PROJECT\nfpkg-rp  running  27115  sqlite  {}\n",
            root.display()
        )
    );
    let j = json(&ok(s.fpkg(&["--json", "server", "list"])));
    assert_eq!(j[0]["stack"], "fpkg-rp");

    s.clear_calls();
    ok(s.fpkg(&["server", "build", "--no-cache-filter", "lua_shared"]));
    let flux = s.flux.canonicalize().unwrap();
    assert_eq!(
        s.calls(),
        [format!(
            "compose --progress auto -p fpkg-rp --project-directory {f} -f {f}/docker-compose.yml -f - build --no-cache-filter lua_shared",
            f = flux.display()
        )]
    );
}
