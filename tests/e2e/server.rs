//! `fpkg server` against a stand-in for the `docker` CLI: a shell script first in `PATH`
//! that keeps the containers, networks and volumes of one stack as files, changes them as
//! `rm`, `volume rm` and `compose up` would, and records how it is called. The tests look
//! at what is left afterwards. `real_compose_resolves_the_override` runs the real
//! `docker compose config`, which creates nothing, when `FPKG_TEST_DOCKER=1`.
#![cfg(unix)]

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use super::{Env, code, json, ok, read, text};

/// The stand-in. Its state is in `$FAKE_DOCKER`:
/// - `containers/`, `networks/` and `volumes/` hold one `<id>.json` per resource, as
///   `docker inspect` describes it; `ps -q`, `network ls` and `volume ls` list those with
///   the label of their `--filter` (`ps -q` takes `ps-takes` seconds, and writes its
///   process id to `ps.pid`, while that file exists), `inspect` joins them (and fails for an id it lacks, or
///   for every id while `inspect-fails` exists), `rm` (which fails while `rm-fails`
///   exists, and takes `rm-takes` seconds), `network rm` (which sends SIGINT to fpkg as it
///   ends while `signal-at-end` exists) and `volume rm` delete them, and `stop` takes
///   `stop-takes` seconds;
/// - `up/` holds what `compose up` adds to them, labelled for the stack it names (volumes
///   that exist stay as they are);
/// - `ports` is what `ps --format` prints, `log` what `logs` prints, `follow` how long
///   `logs -f` then keeps the stream open, `swap/` containers that replace the stack's
///   while `logs -f` runs;
/// - `config.json` is what `compose config --format json` prints, and `compose config`
///   prints the override;
/// - `missing` is the start of the names of the images `image inspect` does not find,
///   until `compose build` builds them, which takes `build-takes` seconds and copies what
///   `during-build/` holds into the state (containers that join the stack, control files); `inputs` is the
///   label of the images with the hash of the files they were built from; `compose-exit`
///   is the exit code of `compose`; `context` the endpoint of the context.
///
/// `compose` keeps the override in `override.yml`, the variables of the compose file in
/// `compose-env` and its directory in `compose-cwd`. Every call goes to `calls`.
const FAKE_DOCKER: &str = r#"#!/bin/sh
d="$FAKE_DOCKER"
echo "$*" >> "$d/calls"
ids() {
  kind=$1; shift; want=""
  while [ $# -gt 0 ]; do
    if [ "$1" = "--filter" ]; then want=${2#label=}; shift; fi
    shift
  done
  for f in "$d/$kind/"*.json; do
    [ -f "$f" ] || continue
    case "$want" in
      "") ;;
      *=*) grep -q "\"${want%%=*}\":\"${want#*=}\"" "$f" || continue ;;
      *) grep -q "\"$want\":" "$f" || continue ;;
    esac
    basename "$f" .json
  done
}
relabel() { sed "s/\"com.docker.compose.project\":\"[^\"]*\"/\"com.docker.compose.project\":\"$2\"/" "$1"; }
fails() {
  if [ -f "$d/inspect-fails" ]; then echo "Error response from daemon: try again" >&2; exit 1; fi
}
join() {
  dir=$1; shift; first=1; missing=0; printf '['
  for id in "$@"; do
    if [ -f "$d/$dir/$id.json" ]; then
      [ $first = 1 ] || printf ','; first=0; cat "$d/$dir/$id.json"
    else missing=1; fi
  done
  printf ']\n'
  if [ $missing = 1 ]; then echo "Error: No such object" >&2; exit 1; fi
}
case "$1" in
  ps)
    case "$*" in
      *--format*) cat "$d/ports" 2>/dev/null || true ;;
      *)
        if [ -f "$d/ps-takes" ]; then echo $$ > "$d/ps.pid"; exec sleep "$(cat "$d/ps-takes")"; fi
        shift; ids containers "$@" ;;
    esac ;;
  inspect) fails; kind=$3; shift 3; join "${kind}s" "$@" ;;
  network)
    case "$2" in
      ls) shift 2; ids networks "$@" ;;
      rm)
        shift 2; for id in "$@"; do rm -f "$d/networks/$id.json"; done
        if [ -f "$d/signal-at-end" ]; then kill -INT "$PPID"; fi ;;
    esac ;;
  volume)
    case "$2" in
      ls) shift 2; ids volumes "$@" ;;
      inspect) fails; shift 2; join volumes "$@" ;;
      rm) shift 2; for id in "$@"; do rm -f "$d/volumes/$id.json"; done ;;
    esac ;;
  stop) if [ -f "$d/stop-takes" ]; then exec sleep "$(cat "$d/stop-takes")"; fi ;;
  rm)
    if [ -f "$d/rm-fails" ]; then echo "Error response from daemon: No such container: gone" >&2; exit 1; fi
    if [ -f "$d/rm-takes" ]; then sleep "$(cat "$d/rm-takes")"; fi
    shift; for id in "$@"; do case "$id" in -*) ;; *) rm -f "$d/containers/$id.json" ;; esac; done ;;
  image)
    for tag; do :; done
    if [ -f "$d/missing" ]; then
      pat=$(cat "$d/missing")
      case "$tag" in "$pat"*) echo "Error response from daemon: No such image: $tag" >&2; exit 1 ;; esac
    fi
    case "$*" in
      *Labels*) cat "$d/inputs" 2>/dev/null || true ;;
      *) echo "sha256:0123" ;;
    esac ;;
  logs)
    cat "$d/log" 2>/dev/null || true
    case "$*" in
      *" -f "*)
        if [ -d "$d/swap" ]; then rm -f "$d/containers/"*.json; cp "$d/swap/"* "$d/containers/"; rm -rf "$d/swap"; fi
        if [ -f "$d/follow" ]; then sleep "$(cat "$d/follow")"; fi ;;
    esac ;;
  context) cat "$d/context" 2>/dev/null || echo "unix:///var/run/docker.sock" ;;
  compose)
    case "$*" in
      *" config --format json"*) cat "$d/config.json"; exit 0 ;;
    esac
    cat > "$d/override.yml"
    {
      for v in FLUX_PROJECT FLUX_PROJECT_PATH FLUX_PORT FLUX_ENV FLUX_MAP FLUX_WORKSHOP_COLLECTION COMPOSE_PROFILES FLUX_UID; do
        eval "set=\${$v+x}; value=\${$v}"
        if [ -n "$set" ]; then echo "$v=$value"; else echo "$v unset"; fi
      done
    } > "$d/compose-env"
    pwd > "$d/compose-cwd"
    code=$(cat "$d/compose-exit" 2>/dev/null || echo 0)
    if [ "$code" != 0 ]; then echo "compose failed" >&2; exit "$code"; fi
    case "$*" in
      *" up -d"*)
        stack=$(echo " $* " | sed -n 's/.* -p \([^ ]*\) .*/\1/p')
        for kind in containers networks; do
          for f in "$d/up/$kind/"*; do [ -f "$f" ] && relabel "$f" "$stack" > "$d/$kind/${f##*/}"; done
        done
        for f in "$d/up/volumes/"*; do
          [ -f "$f" ] || continue; [ -f "$d/volumes/${f##*/}" ] || relabel "$f" "$stack" > "$d/volumes/${f##*/}"
        done ;;
      *" build"*)
        rm -f "$d/missing"
        if [ -d "$d/during-build" ]; then cp -r "$d/during-build/." "$d/"; fi
        if [ -f "$d/build-takes" ]; then exec sleep "$(cat "$d/build-takes")"; fi ;;
      *" config") cat "$d/override.yml" ;;
    esac ;;
  *) echo "fake docker: unknown command $1" >&2; exit 64 ;;
esac
exit 0
"#;

/// A gamemode project `rp` with `packages/flux` linked to a flux checkout that has a
/// compose file, and `packages/gmsv_file` linked to a checkout next to it.
struct Setup {
    env: Env,
    fake: PathBuf,
    bin: PathBuf,
    project: PathBuf,
    flux: PathBuf,
    /// The default stack of the project.
    stack: String,
}

/// The stack of what `compose up` creates until the stand-in labels it for its stack.
const PENDING: &str = "pending";

/// The labels of a resource of `stack` started for `project`, or of one started by hand
/// when `project` is `None`.
fn labels(stack: &str, project: Option<&Path>, service: Option<&str>) -> serde_json::Value {
    let mut l = serde_json::json!({ "com.docker.compose.project": stack });
    if let Some(p) = project {
        l["dev.fluxpkg.project"] = p.display().to_string().into();
    }
    if let Some(s) = service {
        l["com.docker.compose.service"] = s.into();
        if s == "flux" && project.is_some() {
            l["dev.fluxpkg.db"] = "sqlite".into();
        }
    }
    l
}

/// The server container `id` of `stack` as `docker inspect` describes it.
fn container(
    stack: &str,
    id: &str,
    project: Option<&Path>,
    running: bool,
    port: u16,
) -> serde_json::Value {
    serde_json::json!({
        "Id": id,
        "State": { "Running": running, "Status": if running { "running" } else { "exited" }, "StartedAt": "2026-12-03T11:40:12.5Z" },
        "Config": { "Labels": labels(stack, project, Some("flux")) },
        "HostConfig": { "PortBindings": { "27015/udp": [{ "HostPort": port.to_string() }] } }
    })
}

impl Setup {
    fn new() -> Setup {
        let env = Env::new();
        let fake = env.root.join("fake");
        let bin = env.root.join("bin");
        for dir in [
            "containers",
            "networks",
            "volumes",
            "up/containers",
            "up/networks",
            "up/volumes",
        ] {
            std::fs::create_dir_all(fake.join(dir)).unwrap();
        }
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
        make_project(&project);
        let stack = default_stack(&project);
        let s = Setup {
            env,
            fake,
            bin,
            project,
            flux,
            stack,
        };
        s.put(
            "config.json",
            &serde_json::json!({
                "services": {
                    "flux": { "build": { "context": s.flux.display().to_string(), "dockerfile": "Dockerfile.dev" }, "image": "flux-dev" },
                    "postgres": { "image": "postgres:18.7", "profiles": ["postgres"] },
                    "mariadb": { "image": "mariadb:11.8", "profiles": ["mariadb"] }
                },
                "networks": { "default": {} },
                "volumes": { "data": {}, "workshop": {}, "postgres": {}, "mariadb": {} }
            })
            .to_string(),
        );
        s
    }

    fn root(&self) -> PathBuf {
        self.project.canonicalize().unwrap()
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

    fn vars(&self) -> Vec<(String, String)> {
        vec![
            ("PATH".into(), self.path()),
            ("FAKE_DOCKER".into(), self.fake.display().to_string()),
            ("COMPOSE_PROFILES".into(), "postgres".into()),
            ("FLUX_UID".into(), "1234".into()),
        ]
    }

    fn fpkg_vars(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
        self.fpkg_at(&self.project, args, vars)
    }

    fn fpkg_at(&self, dir: &Path, args: &[&str], vars: &[(&str, &str)]) -> Output {
        let base = self.vars();
        let mut all: Vec<(&str, &str)> =
            base.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        all.extend_from_slice(vars);
        self.env.run_in(dir, args, &all, None)
    }

    fn put(&self, name: &str, content: &str) {
        let path = self.fake.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn put_json(&self, name: &str, v: &serde_json::Value) {
        self.put(name, &v.to_string());
    }

    /// The ids in `containers/`, `networks/` or `volumes/`.
    fn left(&self, kind: &str) -> Vec<String> {
        let mut ids: Vec<String> = std::fs::read_dir(self.fake.join(kind))
            .unwrap()
            .flatten()
            .map(|e| {
                e.file_name()
                    .to_string_lossy()
                    .trim_end_matches(".json")
                    .to_string()
            })
            .collect();
        ids.sort();
        ids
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

    fn compose_calls(&self) -> Vec<String> {
        self.calls()
            .into_iter()
            .filter(|c| c.starts_with("compose ") && !c.contains(" config --format json"))
            .collect()
    }

    fn fake_file(&self, name: &str) -> String {
        read(&self.fake.join(name))
    }

    /// What `compose up` creates: the server container (running or not) and the network,
    /// labelled for `project`, and two volumes.
    fn will_start(&self, project: &Path, running: bool) {
        self.put_json(
            "up/containers/c1.json",
            &container(PENDING, "c1", Some(project), running, 27115),
        );
        self.put_json(
            "up/networks/n1.json",
            &serde_json::json!({ "Id": "n1", "Labels": labels(PENDING, Some(project), None) }),
        );
        for v in ["fpkg-rp_data", "fpkg-rp_sqlite"] {
            self.put_json(
                &format!("up/volumes/{v}.json"),
                &serde_json::json!({ "Name": v, "Labels": labels(PENDING, Some(project), None) }),
            );
        }
    }

    /// The default stack, up already as `up` would leave it.
    fn running(&self, project: &Path) {
        self.running_as(&self.stack, project);
    }

    /// The stack `stack`, up already as `up` would leave it.
    fn running_as(&self, stack: &str, project: &Path) {
        self.will_start(project, true);
        let pending = format!("\"com.docker.compose.project\":\"{PENDING}\"");
        let named = format!("\"com.docker.compose.project\":\"{stack}\"");
        for kind in ["containers", "networks", "volumes"] {
            for entry in std::fs::read_dir(self.fake.join("up").join(kind)).unwrap() {
                let entry = entry.unwrap();
                let text = read(&entry.path()).replace(&pending, &named);
                std::fs::write(self.fake.join(kind).join(entry.file_name()), text).unwrap();
            }
        }
    }

    /// A volume of the default stack, made by fpkg for `project` or else by someone else.
    fn volume(&self, name: &str, project: Option<&Path>) {
        self.volume_in(&self.stack, name, project);
    }

    /// A volume of `stack`, made by fpkg for `project` or else by someone else.
    fn volume_in(&self, stack: &str, name: &str, project: Option<&Path>) {
        self.put_json(
            &format!("volumes/{name}.json"),
            &serde_json::json!({ "Name": name, "Labels": labels(stack, project, None) }),
        );
    }

    /// The default stack, started by hand: its container and network lack fpkg's label.
    fn by_hand(&self) {
        self.put_json(
            "containers/h1.json",
            &container(&self.stack, "h1", None, true, 27015),
        );
        self.put_json(
            "networks/hn.json",
            &serde_json::json!({ "Id": "hn", "Labels": labels(&self.stack, None, None) }),
        );
    }
}

/// The default stack of the project at `dir`: `fpkg-rp-` and the first 8 hexadecimal
/// digits of the SHA-256 of its directory.
fn default_stack(dir: &Path) -> String {
    let root = dir.canonicalize().unwrap();
    let hash = fpkg_core::sha256_hex(root.as_os_str().as_encoded_bytes());
    format!("fpkg-rp-{}", &hash[..8])
}

/// A gamemode project at `dir` whose packages are linked from the folder next to it.
fn make_project(dir: &Path) {
    std::fs::create_dir_all(dir.join("packages")).unwrap();
    std::fs::write(dir.join("rp.txt"), "\"rp\"\n{\n\t\"base\" \"base\"\n}\n").unwrap();
    std::fs::write(
        dir.join("packagespec.lua"),
        "Package:describe(function(s)\n  s.name = 'RP'\n  s.version = '0.1.0'\n  s.depends 'flux'\nend)\n",
    )
    .unwrap();
    symlink("../../flux-ce", dir.join("packages/flux")).unwrap();
    symlink("../../gmsv_file", dir.join("packages/gmsv_file")).unwrap();
}

const BOOTED: &str = "Starting the \"rp\" project in the development environment, database adapter: sqlite\r\n\x1b[38;2;0;255;100mBoot complete in 1.5 second(s)\x1b[39m\r\nlua_shared: development (FLUX_ENV)\r\n";

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// The stack named in the status line of `up`.
fn started_stack(o: &Output) -> String {
    let err = stderr(o);
    let line = err
        .lines()
        .find(|l| l.trim_start().starts_with("Starting "))
        .unwrap_or_else(|| panic!("no Starting line in\n{err}"));
    line.trim_start()
        .trim_start_matches("Starting ")
        .split(' ')
        .next()
        .unwrap()
        .to_string()
}

/// The verbs of the `compose` calls: what follows the override.
fn verbs(s: &Setup) -> Vec<String> {
    s.compose_calls()
        .iter()
        .map(|c| c.rsplit(" -f - ").next().unwrap().to_string())
        .collect()
}

#[test]
fn up_starts_the_project_with_its_packages_and_reports() {
    let s = Setup::new();
    let root = s.root();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    let o = ok(s.fpkg_vars(&["server", "up"], &[("FLUX_MAP", "from_the_shell")]));
    assert_eq!(
        stdout(&o),
        "Starting the \"rp\" project in the development environment, database adapter: sqlite\nBoot complete in 1.5 second(s)\n\nNo Lua errors or lua_shared warnings.\n"
    );
    let stack = started_stack(&o);
    assert!(
        stack.starts_with("fpkg-rp-") && stack.len() == "fpkg-rp-".len() + 8,
        "{stack}"
    );
    let flux = s.flux.canonicalize().unwrap();
    assert!(
        stderr(&o).contains(&format!(
            "Starting {stack} (rp on sqlite, development, port 27115) with flux from {}",
            flux.display()
        )),
        "{}",
        text(&o)
    );
    assert!(
        stderr(&o).contains(
            "warning: FLUX_MAP is set, and fpkg server does not read it: --map <map> or FPKG_SERVER_MAP"
        ),
        "{}",
        text(&o)
    );
    assert!(root.join("config").is_dir(), "the mount point is created");
    assert_eq!(s.left("containers"), ["c1"], "the stack is up");
    assert_eq!(
        s.fake_file("compose-cwd").trim(),
        flux.display().to_string()
    );
    assert_eq!(
        s.fake_file("compose-env"),
        format!(
            "FLUX_PROJECT=rp\nFLUX_PROJECT_PATH={r}\nFLUX_PORT=27115\nFLUX_ENV=development\nFLUX_MAP unset\nFLUX_WORKSHOP_COLLECTION unset\nCOMPOSE_PROFILES=\nFLUX_UID=1234\n",
            r = root.display()
        ),
        "fpkg's settings replace the shell's FLUX_ variables, COMPOSE_PROFILES is empty, the rest passes"
    );
    let overlay = s.fake_file("override.yml");
    let label = format!(
        "    labels:\n      dev.fluxpkg.project: \"{}\"\n",
        root.display()
    );
    for section in [
        "\n  \"postgres\":\n",
        "\n  \"mariadb\":\n",
        "networks:\n  \"default\":\n",
        "\n  \"data\":\n",
        "\n  \"workshop\":\n",
        "\n  \"sqlite\":\n",
    ] {
        assert!(
            overlay.contains(&format!("{section}{label}")),
            "{section:?} labelled in\n{overlay}"
        );
    }
    assert!(overlay.contains("    image: \"flux-dev:fpkg-"), "{overlay}");
    assert!(
        overlay.contains(&format!(
            "        source: \"{}\"\n        target: \"/home/steam/flux_server/garrysmod/gamemodes/rp/packages/gmsv_file\"\n",
            s.env.root.join("gmsv_file").display()
        )),
        "{overlay}"
    );

    let o = ok(s.fpkg(&["--json", "server", "errors"]));
    let j = json(&o);
    assert_eq!(j["stack"], stack.as_str());
    assert_eq!(j["report"]["errors"], 0);
    assert!(
        stderr(&o).contains(&format!("the stack {stack} runs {}", root.display())),
        "{}",
        text(&o)
    );
    let j = json(&ok(s.fpkg(&["--json", "server", "up"])));
    assert_eq!(j["port"], 27115);
    assert_eq!(j["project"], root.display().to_string());
    assert_eq!(j["boot"]["booted"], true);
}

#[test]
fn settings_from_flags_configuration_and_environment() {
    let s = Setup::new();
    let root = s.root();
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
    let up = s
        .compose_calls()
        .into_iter()
        .find(|c| c.ends_with(" up -d"))
        .unwrap();
    assert!(
        up.contains(" -p from-config ") && up.ends_with(" -f - --profile mariadb up -d"),
        "{up}"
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
    let up = s
        .compose_calls()
        .into_iter()
        .find(|c| c.ends_with(" up -d"))
        .unwrap();
    assert!(
        up.contains(" -p flux-fpkgdev ") && up.ends_with(" -f - up -d"),
        "{up}"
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

    std::fs::write(root.join(".fpkg/config.toml"), "[server]\nport = 70000\n").unwrap();
    let o = code(s.fpkg(&["server", "up"]), 2);
    assert!(
        stderr(&o).contains("'70000', which is not a port"),
        "{}",
        text(&o)
    );
    ok(s.fpkg(&["server", "up", "--port", "27125"]));
    ok(s.fpkg_vars(&["check"], &[("FPKG_SERVER_PORT", "x")]));
}

#[test]
fn errors_warnings_and_a_boot_that_failed_exit_1() {
    let s = Setup::new();
    let root = s.root();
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
fn wait_follows_a_log_that_stays_open() {
    let s = Setup::new();
    s.running(&s.root());
    s.put("follow", "30");
    s.put("log", "Starting the \"rp\" project\r\nstill loading\r\n");
    let t = Instant::now();
    let o = code(s.fpkg(&["server", "wait", "--timeout", "1"]), 1);
    assert!(
        stdout(&o).starts_with(
            "Starting the \"rp\" project\nFlux did not boot: timed out after 1s. The last lines of the log:\n"
        ),
        "{}",
        text(&o)
    );
    assert!(
        t.elapsed() < Duration::from_secs(10),
        "a child of docker that keeps the log open does not hold fpkg ({:?})",
        t.elapsed()
    );
    s.put("log", BOOTED);
    let t = Instant::now();
    let o = ok(s.fpkg(&["server", "wait", "--timeout", "60"]));
    let took = t.elapsed();
    assert!(stdout(&o).contains("Boot complete in 1.5 second(s)"));
    assert!(
        took >= Duration::from_millis(4500) && took < Duration::from_secs(20),
        "the boot settles for 5 seconds of quiet ({took:?})"
    );
}

#[test]
fn check_removes_what_it_started() {
    let s = Setup::new();
    let root = s.root();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    let o = ok(s.fpkg(&["server", "check"]));
    assert!(s.left("containers").is_empty() && s.left("networks").is_empty());
    assert_eq!(
        s.left("volumes"),
        ["fpkg-rp_data", "fpkg-rp_sqlite"],
        "the volumes stay"
    );
    assert!(
        stderr(&o).contains("(1 container, 1 network)"),
        "{}",
        text(&o)
    );

    s.put("compose-exit", "1");
    s.running(&root);
    let o = code(s.fpkg(&["server", "check"]), 1);
    assert!(
        stderr(&o).contains("docker compose up failed (exit 1)"),
        "{}",
        text(&o)
    );
    assert!(
        s.left("containers").is_empty(),
        "what was there was replaced, and nothing came up"
    );
}

#[test]
fn check_leaves_what_it_did_not_start() {
    let s = Setup::new();
    let root = s.root();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    let other = s.env.root.join("elsewhere");
    s.put_json(
        "swap/c9.json",
        &container(&s.stack, "c9", Some(&other), true, 27115),
    );
    let o = ok(s.fpkg(&["server", "check"]));
    assert!(
        stderr(&o).contains("is no longer this project's, so check leaves it as it is"),
        "{}",
        text(&o)
    );
    assert_eq!(s.left("containers"), ["c9"]);

    std::fs::remove_file(s.fake.join("containers/c9.json")).unwrap();
    s.put_json(
        "swap/c8.json",
        &container(&s.stack, "c8", Some(&root), true, 27115),
    );
    ok(s.fpkg(&["server", "check"]));
    assert_eq!(
        s.left("containers"),
        ["c8"],
        "a container of the same project that check did not create stays"
    );
    assert!(
        s.left("networks").is_empty(),
        "the network check created goes"
    );
}

/// How a test signals fpkg.
#[derive(Clone, Copy, Debug)]
enum Signal {
    /// SIGTERM to fpkg alone.
    Term,
    /// SIGTERM to fpkg twice at once, as `timeout` sends it to fpkg and then to its group.
    TermTwice,
    /// SIGINT to the process group of fpkg, as a Ctrl+C typed in the terminal.
    CtrlC,
    /// Two of those, the second 1.3 seconds after the first.
    CtrlCAgain,
}

/// `fpkg <args>` in the project, in a process group of its own, sent `signal` once the
/// stand-in has been called with `call`; it has to exit 130 within 20 seconds.
fn signalled(s: &Setup, args: &[&str], call: &str, signal: Signal) -> Output {
    let o = signalled_at(s, args, call, 1, signal);
    assert_eq!(o.status.code(), Some(130), "{signal:?}: {}", text(&o));
    o
}

/// `fpkg <args>` in the project, in a process group of its own, sent `signal` once the
/// stand-in has been called with `call` the `nth` time; it has to end within 20 seconds.
fn signalled_at(s: &Setup, args: &[&str], call: &str, nth: usize, signal: Signal) -> Output {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(env!("CARGO_BIN_EXE_fpkg"));
    c.args(args)
        .current_dir(&s.project)
        .env("PWD", &s.project)
        .env("FPKG_CACHE_DIR", s.env.root.join("cache"))
        .env("FPKG_CONFIG_DIR", s.env.root.join("config"))
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for (k, v) in s.vars() {
        c.env(k, v);
    }
    let child = c.spawn().unwrap();
    let t = Instant::now();
    while s.calls().iter().filter(|l| l.starts_with(call)).count() < nth {
        assert!(t.elapsed() < Duration::from_secs(20), "no {call} in time");
        std::thread::sleep(Duration::from_millis(50));
    }
    let pid = child.id().to_string();
    let group = format!("-{pid}");
    let kills: Vec<Vec<&str>> = match signal {
        Signal::Term => vec![vec!["-TERM", &pid]],
        Signal::TermTwice => vec![vec!["-TERM", &pid], vec!["-TERM", &group]],
        Signal::CtrlC => vec![vec!["-INT", "--", &group]],
        Signal::CtrlCAgain => vec![vec!["-INT", "--", &group], vec!["-INT", "--", &group]],
    };
    for (i, args) in kills.iter().enumerate() {
        if i > 0 && matches!(signal, Signal::CtrlCAgain) {
            std::thread::sleep(Duration::from_millis(1300));
        }
        assert!(Command::new("kill").args(args).status().unwrap().success());
    }
    let o = child.wait_with_output().unwrap();
    assert!(t.elapsed() < Duration::from_secs(20), "{}", text(&o));
    o
}

#[test]
fn check_removes_what_it_started_after_a_signal() {
    let s = Setup::new();
    let root = s.root();
    s.will_start(&root, true);
    s.put("follow", "30");
    s.put("log", "Starting the \"rp\" project\r\n");
    for signal in [Signal::Term, Signal::TermTwice, Signal::CtrlC] {
        s.clear_calls();
        let o = signalled(&s, &["server", "check"], "logs -f", signal);
        assert!(
            s.left("containers").is_empty() && s.left("networks").is_empty(),
            "{signal:?}: {}",
            text(&o)
        );
        assert!(
            stdout(&o).contains("Flux did not boot: interrupted."),
            "{}",
            text(&o)
        );
        assert!(
            stderr(&o).contains(&format!(
                "interrupted: removing the stack {}; another Ctrl+C a second from now quits at once",
                s.stack
            )),
            "{}",
            text(&o)
        );
    }

    s.clear_calls();
    s.put("missing", "flux-dev:fpkg-");
    s.put("build-takes", "30");
    let o = signalled(
        &s,
        &["server", "check"],
        "compose --progress auto",
        Signal::Term,
    );
    assert_eq!(verbs(&s), ["build flux"], "nothing starts: {}", text(&o));
    assert!(s.left("containers").is_empty());
}

#[test]
fn a_signal_during_a_removal_goes_on_to_remove() {
    let s = Setup::new();
    let root = s.root();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    s.put("stop-takes", "30");
    let o = signalled(&s, &["server", "check"], "stop ", Signal::CtrlC);
    assert!(
        s.left("containers").is_empty() && s.left("networks").is_empty(),
        "check removes the stack it started: {}",
        text(&o)
    );
    assert!(
        s.calls().iter().any(|c| c.starts_with("rm -f -v ")),
        "{:?}",
        s.calls()
    );

    s.running(&root);
    s.clear_calls();
    let o = signalled(&s, &["server", "check"], "stop ", Signal::CtrlC);
    assert!(
        s.left("containers").is_empty() && verbs(&s).is_empty(),
        "the old stack is removed and nothing starts: {}",
        text(&o)
    );
    assert!(
        stderr(&o).contains(&format!(
            "interrupted: finishing the removal of what was left of the stack {n}, and starting nothing; another Ctrl+C a second from now quits at once\n     Removed {n} (1 container, 1 network)\nNothing was started.\n",
            n = s.stack
        )),
        "{}",
        text(&o)
    );

    for (args, hint) in [
        (
            vec!["server", "down", "--volumes"],
            "fpkg server down --volumes".to_string(),
        ),
        (
            vec!["server", "down", "--volumes", "--stack", &s.stack],
            format!("fpkg server down --stack {} --volumes", s.stack),
        ),
    ] {
        s.running(&root);
        s.clear_calls();
        let o = signalled(&s, &args, "stop ", Signal::CtrlC);
        assert!(
            s.left("containers").is_empty() && s.left("networks").is_empty(),
            "{}",
            text(&o)
        );
        assert_eq!(
            s.left("volumes"),
            ["fpkg-rp_data", "fpkg-rp_sqlite"],
            "a signal keeps the volumes: {}",
            text(&o)
        );
        assert!(
            !s.calls().iter().any(|c| c.starts_with("volume rm")),
            "{:?}",
            s.calls()
        );
        assert!(
            stderr(&o).contains(&format!(
                "interrupted: removing the containers and network of the stack {n}, and leaving its volumes; another Ctrl+C a second from now quits at once\n     Removed {n} (1 container, 1 network, 0 volumes)\nwarning: left the volumes of the stack {n} after the signal: fpkg-rp_data fpkg-rp_sqlite; {hint} deletes them, and what they hold is lost\n",
                n = s.stack
            )),
            "{args:?}: {}",
            text(&o)
        );
    }

    std::fs::remove_file(s.fake.join("stop-takes")).unwrap();
    s.put("rm-takes", "3");
    s.running(&root);
    s.clear_calls();
    let o = signalled(&s, &["server", "down"], "rm -f", Signal::CtrlCAgain);
    assert!(
        stderr(&o).ends_with(
            "\nfpkg: quit at once; a docker step of a removal that was under way runs on, nothing more is done, and fpkg server down, with the --stack you gave if you gave one, removes what is left of the stack\n"
        ),
        "a second Ctrl+C a second later quits: {}",
        text(&o)
    );
    let t = Instant::now();
    while !s.left("containers").is_empty() {
        assert!(t.elapsed() < Duration::from_secs(10), "docker rm runs on");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(s.left("networks"), ["n1"], "what comes after it is left");

    s.put("rm-takes", "1");
    s.running(&root);
    s.clear_calls();
    let o = signalled(&s, &["server", "down"], "rm -f", Signal::CtrlC);
    assert!(
        s.left("containers").is_empty() && s.left("networks").is_empty(),
        "a Ctrl+C typed in the terminal does not reach docker rm: {}",
        text(&o)
    );
}

#[test]
fn a_signal_after_the_last_step_has_its_line() {
    let s = Setup::new();
    s.running(&s.root());
    s.put("signal-at-end", "");
    let o = code(s.fpkg(&["server", "down"]), 130);
    let err = stderr(&o);
    assert!(s.left("containers").is_empty() && s.left("networks").is_empty());
    assert_eq!(err.matches("interrupted: ").count(), 1, "{err}");
    assert!(
        err.contains(
            "interrupted: the signal came after the last step, so nothing was left unfinished\n"
        ) || err.contains(&format!(
            "interrupted: finishing the removal of the stack {}; another Ctrl+C",
            s.stack
        )),
        "{err}"
    );
}

#[test]
fn a_removal_that_fails_names_what_finishes_it() {
    let s = Setup::new();
    s.running(&s.root());
    s.put("rm-fails", "");
    let o = code(s.fpkg(&["server", "down"]), 1);
    assert!(
        stderr(&o).contains(&format!(
            "docker rm failed: Error response from daemon: No such container: gone. Something else removed part of the stack {} meanwhile. fpkg server down finishes the removal",
            s.stack
        )),
        "{}",
        text(&o)
    );
    let o = code(s.fpkg(&["server", "down", "--volumes"]), 1);
    assert!(
        stderr(&o).contains(
            "fpkg server down --volumes finishes the removal, and what its volumes hold is lost"
        ),
        "{}",
        text(&o)
    );
    let o = code(s.fpkg(&["server", "down", "--stack", &s.stack]), 1);
    assert!(
        stderr(&o).contains(&format!(
            "fpkg server down --stack {} finishes the removal",
            s.stack
        )),
        "the hint names the stack as the command did: {}",
        text(&o)
    );
}

#[test]
fn a_signal_before_the_old_stack_is_removed_leaves_it() {
    let s = Setup::new();
    let root = s.root();
    s.running(&root);
    s.put("missing", "flux-dev:fpkg-");
    s.put("during-build/ps-takes", "30");
    let o = signalled_at(&s, &["server", "up"], "ps -a", 2, Signal::CtrlC);
    assert_eq!(o.status.code(), Some(130), "{}", text(&o));
    assert!(
        stderr(&o).contains(&format!(
            "interrupted: stopping, and leaving the stack {n} as it was; another Ctrl+C a second from now quits at once\nThe stack {n} is as it was, and nothing was started.\n",
            n = s.stack
        )),
        "{}",
        text(&o)
    );
    assert_eq!(s.left("containers"), ["c1"]);
    assert_eq!(verbs(&s), ["build flux"], "{:?}", s.calls());
    assert!(!s.calls().iter().any(|c| c.starts_with("stop ")));
}

#[test]
fn a_docker_call_that_reads_ends_with_fpkg() {
    let s = Setup::new();
    s.put("ps-takes", "30");
    let o = signalled_at(&s, &["server", "list"], "ps -a", 1, Signal::CtrlC);
    assert_eq!(o.status.code(), None, "Ctrl+C ends list: {}", text(&o));
    let pid = s.fake_file("ps.pid");
    let t = Instant::now();
    while Command::new("kill")
        .args(["-0", pid.trim()])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
    {
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "docker ps outlives fpkg"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_stack_that_changes_while_the_image_is_built() {
    let s = Setup::new();
    let root = s.root();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    s.put("missing", "flux-dev:fpkg-");
    s.put_json(
        "during-build/containers/h1.json",
        &container(&s.stack, "h1", None, true, 27015),
    );
    let o = code(s.fpkg(&["server", "up"]), 2);
    assert!(
        stderr(&o).contains(&format!(
            "the stack {n} changed while fpkg got ready to start it: the stack {n} was not started by fpkg server",
            n = s.stack
        )),
        "{}",
        text(&o)
    );
    assert_eq!(verbs(&s), ["build flux"]);
    assert_eq!(s.left("containers"), ["h1"]);
}

#[test]
fn a_container_that_compose_run_made_by_hand() {
    let s = Setup::new();
    let root = s.root();
    s.running(&root);
    s.put_json(
        "containers/0123456789abcdef.json",
        &serde_json::json!({
            "Id": "0123456789abcdef",
            "State": { "Running": true, "Status": "running", "StartedAt": "2026-12-03T11:40:12.5Z" },
            "Config": { "Labels": {
                "com.docker.compose.project": s.stack,
                "com.docker.compose.service": "flux",
                "com.docker.compose.oneoff": "True"
            } }
        }),
    );
    for args in [vec!["server", "up"], vec!["server", "down"]] {
        let o = code(s.fpkg(&args), 2);
        assert!(
            stderr(&o).contains(&format!(
                "the stack {} has containers that docker compose run made without fpkg server (0123456789ab), which leaves them as they are: once they are done, docker rm -f 0123456789ab removes them; or choose another --stack",
                s.stack
            )),
            "{args:?}: {}",
            text(&o)
        );
    }
    assert_eq!(s.left("containers"), ["0123456789abcdef", "c1"]);
}

#[test]
fn a_stack_fpkg_did_not_start_is_left_alone() {
    let s = Setup::new();
    s.by_hand();
    s.clear_calls();
    for args in [
        vec!["server", "up"],
        vec!["server", "check"],
        vec!["server", "down"],
        vec!["server", "down", "--volumes"],
        vec!["server", "console", "status"],
    ] {
        let o = code(s.fpkg(&args), 2);
        assert!(
            stderr(&o).contains("was not started by fpkg server"),
            "{args:?}: {}",
            text(&o)
        );
    }
    assert!(s.compose_calls().is_empty(), "{:?}", s.calls());
    assert_eq!(s.left("containers"), ["h1"]);
    assert_eq!(s.left("networks"), ["hn"]);
    s.put("log", BOOTED);
    let o = ok(s.fpkg(&["server", "errors"]));
    assert!(
        stderr(&o).contains("was not started by fpkg server"),
        "{}",
        text(&o)
    );
    ok(s.fpkg(&["server", "logs"]));
}

#[test]
fn another_checkout_of_the_project() {
    let s = Setup::new();
    let root = s.root();
    let second = s.env.root.join("rp2");
    make_project(&second);
    let second = second.canonicalize().unwrap();
    s.running_as("shared", &root);
    s.put("log", BOOTED);
    let shared = [("FPKG_SERVER_STACK", "shared")];

    let o = code(s.fpkg_at(&second, &["server", "up"], &shared), 2);
    assert!(
        stderr(&o).contains(&format!(
            "the stack shared runs {}, which is another checkout: choose another --stack",
            root.display()
        )),
        "{}",
        text(&o)
    );
    assert!(!stderr(&o).contains("server down"), "{}", text(&o));
    for (args, command, what) in [
        (
            vec!["server", "down"],
            "down",
            "remove its containers and network",
        ),
        (
            vec!["server", "console", "status"],
            "console",
            "type into it",
        ),
    ] {
        let o = code(s.fpkg_at(&second, &args, &shared), 2);
        assert!(
            stderr(&o).contains(&format!(
                "the stack shared runs {r}, not this project ({}): run fpkg server {command} in {r}, or pass --stack shared to {what} anyway",
                second.display(),
                r = root.display(),
            )),
            "{args:?}: {}",
            text(&o)
        );
    }
    let refusal = format!(
        "the volumes of the stack shared (fpkg-rp_data fpkg-rp_sqlite) were created for {r}, not this project ({}), and fpkg server removes volumes only in the checkout they were created for: run fpkg server down --volumes --stack shared in {r}; if that checkout is gone, docker volume rm fpkg-rp_data fpkg-rp_sqlite removes them, and what they hold is lost",
        second.display(),
        r = root.display(),
    );
    for (args, vars) in [
        (vec!["server", "down", "--volumes"], &shared[..]),
        (
            vec!["server", "down", "--volumes", "--stack", "shared"],
            &[][..],
        ),
    ] {
        let o = code(s.fpkg_at(&second, &args, vars), 2);
        assert!(
            stderr(&o).contains(&refusal) && !stderr(&o).contains("pass --stack"),
            "{args:?}: {}",
            text(&o)
        );
    }
    assert_eq!(s.left("containers"), ["c1"]);
    assert_eq!(s.left("volumes"), ["fpkg-rp_data", "fpkg-rp_sqlite"]);
    let o = ok(s.fpkg_at(&second, &["server", "errors"], &shared));
    assert!(
        stderr(&o).contains(&format!(
            "warning: the stack shared runs {}, not this project ({})",
            root.display(),
            second.display()
        )),
        "{}",
        text(&o)
    );
    let outside = s.env.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let o = code(s.fpkg_at(&outside, &["server", "down"], &shared), 2);
    assert!(
        stderr(&o).contains("and there is no project here: run fpkg server down in"),
        "{}",
        text(&o)
    );
    ok(s.fpkg_at(&second, &["server", "down", "--stack", "shared"], &[]));
    assert!(s.left("containers").is_empty() && s.left("networks").is_empty());
    assert_eq!(s.left("volumes"), ["fpkg-rp_data", "fpkg-rp_sqlite"]);
    ok(s.fpkg_at(&root, &["server", "down", "--volumes"], &shared));
    assert!(s.left("volumes").is_empty());
}

#[test]
fn volumes_fpkg_did_not_create_stay() {
    let s = Setup::new();
    let root = s.root();
    s.volume("fpkg-rp_data", None);
    s.volume("fpkg-rp_sqlite", None);
    let o = code(s.fpkg(&["server", "down", "--volumes"]), 2);
    assert!(
        stderr(&o).contains(&format!(
            "fpkg server did not create the volumes of the stack {} (fpkg-rp_data fpkg-rp_sqlite), so it leaves them: docker volume rm fpkg-rp_data fpkg-rp_sqlite removes them, and what they hold is lost",
            s.stack
        )),
        "{}",
        text(&o)
    );
    s.will_start(&root, true);
    s.put("log", BOOTED);
    let o = code(s.fpkg(&["server", "up"]), 2);
    let err = stderr(&o);
    assert!(
        err.contains("has volumes that fpkg server did not create")
            && err.contains(
                "docker volume rm fpkg-rp_data fpkg-rp_sqlite, and what they hold is lost"
            )
            && err.contains("choose another --stack"),
        "{err}"
    );
    assert!(s.compose_calls().is_empty(), "{:?}", s.calls());
    assert_eq!(s.left("volumes"), ["fpkg-rp_data", "fpkg-rp_sqlite"]);
    ok(s.fpkg(&["server", "down"]));
    assert_eq!(s.left("volumes"), ["fpkg-rp_data", "fpkg-rp_sqlite"]);

    std::fs::remove_file(s.fake.join("volumes/fpkg-rp_data.json")).unwrap();
    std::fs::remove_file(s.fake.join("volumes/fpkg-rp_sqlite.json")).unwrap();
    s.volume("fpkg-rp_data", Some(&root));
    s.volume("fpkg-rp_workshop", Some(&root));
    let o = ok(s.fpkg(&["server", "down", "--volumes"]));
    assert!(
        stderr(&o).contains("(0 containers, 0 networks, 2 volumes)"),
        "{}",
        text(&o)
    );
    assert!(s.left("volumes").is_empty());

    s.running(&root);
    s.volume("fpkg-rp_hand", None);
    s.volume_in("another-stack", "another-stack_data", Some(&root));
    let o = ok(s.fpkg(&["server", "down", "--volumes"]));
    assert!(
        stderr(&o).contains("(1 container, 1 network, 2 volumes)")
            && stderr(&o).contains(
                "left the volumes fpkg server did not create: fpkg-rp_hand (docker volume rm fpkg-rp_hand removes them, and what they hold is lost)"
            ),
        "{}",
        text(&o)
    );
    assert_eq!(
        s.left("volumes"),
        ["another-stack_data", "fpkg-rp_hand"],
        "only the volumes of the stack"
    );

    std::fs::remove_file(s.fake.join("volumes/fpkg-rp_hand.json")).unwrap();
    let other = s.env.root.join("elsewhere");
    s.volume_in("fpkg-rp", "fpkg-rp_data", Some(&other));
    let o = code(s.fpkg(&["server", "up", "--stack", "fpkg-rp"]), 2);
    assert!(
        stderr(&o).contains(&format!(
            "the volumes of the stack fpkg-rp were created for {}",
            other.display()
        )),
        "{}",
        text(&o)
    );
    let o = code(
        s.fpkg(&["server", "down", "--volumes", "--stack", "fpkg-rp"]),
        2,
    );
    assert!(
        stderr(&o).contains(&format!(
            "were created for {o}, not this project ({}), and fpkg server removes volumes only in the checkout they were created for: run fpkg server down --volumes --stack fpkg-rp in {o}; if that checkout is gone",
            root.display(),
            o = other.display()
        )),
        "{}",
        text(&o)
    );
    assert_eq!(s.left("volumes"), ["another-stack_data", "fpkg-rp_data"]);
}

#[test]
fn a_failed_inspect_stops_what_would_change_the_stack() {
    let s = Setup::new();
    let root = s.root();
    s.running(&root);
    s.put("log", BOOTED);
    s.put("inspect-fails", "");
    s.clear_calls();
    for args in [
        vec!["server", "up"],
        vec!["server", "check"],
        vec!["server", "down", "--volumes"],
        vec!["server", "console", "status"],
        vec!["server", "errors"],
    ] {
        let o = code(s.fpkg(&args), 1);
        assert!(
            stderr(&o).contains("so fpkg cannot tell who started it"),
            "{args:?}: {}",
            text(&o)
        );
    }
    assert!(s.compose_calls().is_empty(), "{:?}", s.calls());
    assert_eq!(s.left("containers"), ["c1"]);
    assert_eq!(s.left("volumes"), ["fpkg-rp_data", "fpkg-rp_sqlite"]);
}

#[test]
fn variables_of_the_script_are_named_and_not_read() {
    let s = Setup::new();
    let root = s.root();
    s.running(&root);
    s.put("log", BOOTED);
    let script = [
        ("FLUX_SERVER_PROJECT", "flux-agent"),
        ("FLUX_PORT", "27125"),
        ("FLUX_CE", "/elsewhere"),
    ];
    let o = ok(s.fpkg_vars(&["server", "errors"], &script));
    let err = stderr(&o);
    for want in [
        "FLUX_SERVER_PROJECT is set, and fpkg server does not read it: --stack <name> or FPKG_SERVER_STACK",
        "FLUX_PORT is set, and fpkg server does not read it: --port <port> or FPKG_SERVER_PORT",
        "FLUX_CE is set, and fpkg server does not read it: --flux <dir>, or fpkg link <dir> in the project",
    ] {
        assert!(err.contains(want), "{want} in\n{err}");
    }
    let o = code(s.fpkg_vars(&["server", "down"], &script), 2);
    assert!(
        stderr(&o).contains("FLUX_SERVER_PROJECT is set, which fpkg server does not read"),
        "{}",
        text(&o)
    );
    assert_eq!(s.left("containers"), ["c1"]);
    let stack = json(&ok(s.fpkg(&["--json", "server", "errors"])))["stack"]
        .as_str()
        .unwrap()
        .to_string();
    ok(s.fpkg_vars(&["server", "down", "--stack", &stack], &script));
    assert!(s.left("containers").is_empty());
}

#[test]
fn the_port_of_a_stack() {
    let s = Setup::new();
    let root = s.root();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    s.put(
        "ports",
        "flux-agent\tflux-agent-flux-1\t0.0.0.0:27115->27015/udp, 0.0.0.0:27115->27015/tcp\n\tlonely\t0.0.0.0:27116->27015/tcp\n",
    );
    let o = ok(s.fpkg(&["server", "up"]));
    assert!(stderr(&o).contains(", port 27117)"), "{}", text(&o));
    assert!(s.fake_file("compose-env").contains("FLUX_PORT=27117\n"));
    let o = code(s.fpkg(&["server", "up", "--port", "27115"]), 2);
    assert!(
        stderr(&o).contains(
            "port 27115 is published by the stack flux-agent (container flux-agent-flux-1): choose another --port"
        ),
        "{}",
        text(&o)
    );
    s.put_json(
        "containers/c1.json",
        &container(&s.stack, "c1", Some(&root), true, 27200),
    );
    let o = ok(s.fpkg(&["server", "up"]));
    assert!(
        stderr(&o).contains(", port 27200)"),
        "a stack keeps its port: {}",
        text(&o)
    );
}

#[test]
fn images_are_built_or_pulled_before_the_boot() {
    let s = Setup::new();
    let root = s.root();
    s.will_start(&root, true);
    s.put("log", BOOTED);
    s.put("missing", "flux-dev:fpkg-");
    let flux = s.flux.canonicalize().unwrap();
    let o = ok(s.fpkg(&["server", "up"]));
    let err = stderr(&o);
    let building = err
        .lines()
        .find(|l| l.trim_start().starts_with("Building flux-dev:fpkg-"))
        .unwrap_or_else(|| panic!("{err}"));
    assert!(
        building.contains(&format!("from {} (each checkout", flux.display())),
        "{building}"
    );
    assert_eq!(verbs(&s), ["build flux", "up -d"]);
    assert!(
        s.calls()
            .iter()
            .any(|c| c.starts_with("compose --progress auto ") && c.ends_with(" build flux"))
    );

    let overlay = s.fake_file("override.yml");
    let inputs = overlay
        .lines()
        .find_map(|l| l.trim().strip_prefix("dev.fluxpkg.inputs: "))
        .unwrap_or_else(|| panic!("{overlay}"))
        .trim_matches('"')
        .to_string();
    let tag = overlay
        .lines()
        .find_map(|l| l.trim().strip_prefix("image: "))
        .unwrap()
        .trim_matches('"')
        .to_string();
    s.put("inputs", &inputs);
    let stale = "was built from other versions of the Dockerfile or the files in docker/";
    let o = ok(s.fpkg(&["server", "up"]));
    assert!(!stderr(&o).contains(stale), "{}", text(&o));
    std::fs::create_dir_all(s.flux.join("docker")).unwrap();
    std::fs::write(s.flux.join("docker/entrypoint.sh"), "#!/bin/sh\n").unwrap();
    let o = ok(s.fpkg(&["server", "up"]));
    assert!(
        stderr(&o).contains(&format!(
            "warning: the image {tag} {stale} of {}: fpkg server build rebuilds it",
            flux.display()
        )),
        "{}",
        text(&o)
    );

    s.clear_calls();
    s.put("missing", "postgres:");
    let o = ok(s.fpkg(&["server", "up", "--db", "postgres"]));
    assert!(stderr(&o).contains("Pulling postgres:18.7"), "{}", text(&o));
    assert_eq!(verbs(&s), ["pull postgres", "--profile postgres up -d"]);

    s.clear_calls();
    let o = ok(s.fpkg(&["server", "build", "--no-cache-filter", "lua_shared"]));
    assert!(
        stderr(&o).contains(&format!("from {}", flux.display()))
            && stderr(&o).contains("Building flux-dev:fpkg-"),
        "{}",
        text(&o)
    );
    let build = s.compose_calls();
    assert_eq!(build.len(), 1);
    assert!(
        build[0].contains(" -p fpkg-build ")
            && build[0].ends_with(" -f - build --no-cache-filter lua_shared"),
        "{build:?}"
    );
    let overlay = s.fake_file("override.yml");
    assert!(
        overlay.starts_with("services:\n  flux:\n    image: \"flux-dev:fpkg-"),
        "{overlay}"
    );
    let outside = s.env.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    ok(s.fpkg_at(&outside, &["server", "build", "--flux", "../flux-ce"], &[]));
    std::fs::create_dir_all(root.join(".fpkg")).unwrap();
    std::fs::write(root.join(".fpkg/config.toml"), "[server]\ndb = \"pg\"\n").unwrap();
    ok(s.fpkg(&["server", "build"]));
}

#[test]
fn config_prints_what_compose_resolves() {
    let s = Setup::new();
    let o = ok(s.fpkg(&[
        "server",
        "config",
        "--db",
        "postgres",
        "--stack",
        "flux-fpkgdev",
    ]));
    assert!(
        stdout(&o).contains("dev.fluxpkg.db: \"postgres\""),
        "{}",
        text(&o)
    );
    let call = s.compose_calls().pop().unwrap();
    assert!(call.ends_with(" -f - --profile postgres config"), "{call}");
    assert!(s.left("containers").is_empty(), "config starts nothing");

    s.put(
        "ports",
        "flux-agent\tflux-agent-flux-1\t0.0.0.0:27115->27015/udp\n",
    );
    let o = ok(s.fpkg(&["server", "config", "--port", "27115"]));
    assert!(
        stderr(&o).contains(
            "warning: port 27115 is published by the stack flux-agent (container flux-agent-flux-1): choose another --port; up would stop there, and this shows the stack on port 27115"
        ),
        "{}",
        text(&o)
    );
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
            stderr(&o).contains("is not up (fpkg server up starts it)"),
            "{args:?}: {}",
            text(&o)
        );
    }
    let root = s.root();
    s.put_json(
        "containers/c1.json",
        &container(&s.stack, "c1", Some(&root), false, 27115),
    );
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
    code(s.fpkg(&["server", "console", "lua_run", "x\u{3}"]), 2);
}

#[test]
fn logs_lose_their_escapes() {
    let s = Setup::new();
    s.running(&s.root());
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
    let root = s.root();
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
    let w = other.canonicalize().unwrap();
    assert_eq!(s.fake_file("compose-cwd").trim(), w.display().to_string());
    let up = s.compose_calls().pop().unwrap();
    assert!(
        up.contains(&format!(
            "--project-directory {w} -f {w}/docker-compose.yml -f {w}/docker-compose.override.yml -f -",
            w = w.display()
        )),
        "{up}"
    );
    assert!(
        s.fake_file("override.yml")
            .contains(&format!("dev.fluxpkg.flux: \"{}\"", w.display()))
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
    let o = code(s.fpkg_at(&s.flux.clone(), &["server", "up"], &[]), 2);
    assert!(
        stderr(&o).contains("is not a gamemode project"),
        "{}",
        text(&o)
    );
    let outside = s.env.root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    let o = code(s.fpkg_at(&outside, &["server", "errors"], &[]), 2);
    assert!(stderr(&o).contains("--stack"), "{}", text(&o));
    s.running(&s.root());
    s.put("log", BOOTED);
    ok(s.fpkg_at(&outside, &["server", "errors", "--stack", &s.stack], &[]));
    let project = s.project.display().to_string();
    ok(s.fpkg_at(&outside, &["--project", &project, "server", "errors"], &[]));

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
fn list() {
    let s = Setup::new();
    let root = s.root();
    let o = ok(s.fpkg(&["server", "list"]));
    assert!(stderr(&o).contains("no stacks started by fpkg server"));
    s.running(&root);
    s.put_json(
        "containers/x1.json",
        &container("by-hand", "x1", None, true, 27015),
    );
    let o = ok(s.fpkg(&["server", "list"]));
    assert_eq!(
        stdout(&o),
        format!(
            "{:<w$}  STATE    PORT   DB      PROJECT\n{:<w$}  running  27115  sqlite  {}\n",
            "STACK",
            s.stack,
            root.display(),
            w = s.stack.len()
        )
    );
    let j = json(&ok(s.fpkg(&["--json", "server", "list"])));
    assert_eq!(j[0]["stack"], s.stack.as_str());
    assert_eq!(j.as_array().unwrap().len(), 1);
}

/// The real `docker compose config` on a checkout whose `.env` names a profile: what fpkg
/// gives Compose resolves, every service, network and volume gets the label, and only
/// `--db` picks a profile. Compose creates nothing for `config`. Runs with
/// `FPKG_TEST_DOCKER=1`.
#[test]
fn real_compose_resolves_the_override() {
    if std::env::var("FPKG_TEST_DOCKER").as_deref() != Ok("1") {
        eprintln!("skipped: set FPKG_TEST_DOCKER=1 to run it against Docker");
        return;
    }
    let env = Env::new();
    let flux = env.root.join("flux-ce");
    std::fs::create_dir_all(&flux).unwrap();
    std::fs::write(
        flux.join("docker-compose.yml"),
        "services:\n  flux:\n    build:\n      context: .\n      dockerfile: Dockerfile.dev\n    image: flux-dev\n    ports:\n      - \"${FLUX_PORT:-27015}:27015/udp\"\n    volumes:\n      - type: bind\n        source: ${FLUX_PROJECT_PATH:-../hl2rp}\n        target: /home/steam/flux_server/garrysmod/gamemodes/${FLUX_PROJECT:-hl2rp}\n      - data:/home/steam/data\n  postgres:\n    image: postgres:18.7\n    profiles: [postgres]\n    volumes:\n      - postgres:/var/lib/postgresql\nvolumes:\n  data:\n  postgres:\n",
    )
    .unwrap();
    std::fs::write(flux.join("Dockerfile.dev"), "FROM scratch\n").unwrap();
    std::fs::write(flux.join(".env"), "COMPOSE_PROFILES=postgres\n").unwrap();
    let project = env.root.join("rp");
    std::fs::create_dir_all(project.join("packages")).unwrap();
    std::fs::write(project.join("rp.txt"), "\"rp\" {}\n").unwrap();
    std::fs::write(
        project.join("packagespec.lua"),
        "Package:describe(function(s)\n  s.name = 'RP'\n  s.version = '0.1.0'\nend)\n",
    )
    .unwrap();
    symlink("../../flux-ce", project.join("packages/flux")).unwrap();
    let run = |db: &str| {
        ok(env.run_in(
            &project,
            &[
                "server",
                "config",
                "--stack",
                "fpkg-e2e-config",
                "--port",
                "27129",
                "--db",
                db,
            ],
            &[],
            None,
        ))
    };
    let sqlite = stdout(&run("sqlite"));
    let root = project.canonicalize().unwrap();
    assert!(!sqlite.contains("\n  postgres:\n    image"), "{sqlite}");
    assert!(
        sqlite.contains(&format!("dev.fluxpkg.project: {}", root.display())),
        "{sqlite}"
    );
    for volume in ["fpkg-e2e-config_data", "fpkg-e2e-config_sqlite"] {
        assert!(
            sqlite.contains(&format!("name: {volume}")),
            "{volume} in\n{sqlite}"
        );
    }
    assert!(sqlite.contains("image: flux-dev:fpkg-"), "{sqlite}");
    assert!(sqlite.contains("published: \"27129\""), "{sqlite}");
    let postgres = stdout(&run("postgres"));
    assert!(postgres.contains("\n  postgres:\n"), "{postgres}");
}
