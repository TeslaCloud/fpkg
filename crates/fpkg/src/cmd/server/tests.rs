use std::path::Path;
use std::time::{Duration, Instant};

use clap::Parser;
use fpkg_core::config::Config;
use fpkg_core::spec::Env;

use super::console::{self, Reading};
use super::report::{self, Boot, Kind, Report};
use super::*;
use crate::{Cli, Cmd, ServerCmd};

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/server")
        .join(name);
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    String::from_utf8_lossy(&bytes).into_owned()
}

#[test]
fn plain_drops_control_sequences_and_charsets_only() {
    assert_eq!(
        report::plain("\x1b[38;2;156;241;255m2\x1b[39m\x1b[?25l ok\x1b(B!\x1b)0"),
        "2 ok!"
    );
    assert_eq!(
        report::plain("\x1b]0;title\x07 \x1b x \x1b[12 \x1b(é"),
        "\x1b]0;title\x07 \x1b x \x1b[12 \x1b(é",
        "an operating system command, a lone escape, an unfinished sequence and a non-ASCII charset stay"
    );
    assert_eq!(report::plain("héllo \x1b[1mwörld\x1b[0m"), "héllo wörld");
}

#[test]
fn lines_end_in_any_newline() {
    assert_eq!(report::lines_of("a\r\nb\rc\nd"), vec!["a", "b", "c", "d"]);
    assert_eq!(report::lines_of("a\r\n"), vec!["a", ""]);
    assert_eq!(report::lines_of(""), vec![""]);
    assert_eq!(report::lines_of("\r\r\n"), vec!["", "", ""]);
}

/// The report of each log fixture is the one the old Python script gave for it, byte for
/// byte (the `.report` files were written by its `report` function).
#[test]
fn reports_match_the_old_script() {
    for name in ["boot", "synthetic"] {
        let log = fixture(&format!("{name}.log"));
        let expected = fixture(&format!("{name}.report"));
        assert_eq!(Report::of(&log).render(), expected, "{name}.log");
    }
}

#[test]
fn scan_sorts_errors_red_text_and_warnings() {
    let entries = report::scan(&fixture("synthetic.log"));
    let kinds: Vec<(Kind, usize)> = entries.iter().map(|e| (e.kind, e.count)).collect();
    assert_eq!(
        kinds,
        [
            (Kind::Warning, 1),
            (Kind::Warning, 2),
            (Kind::Warning, 1),
            (Kind::Warning, 2),
            (Kind::Error, 2),
            (Kind::Error, 1),
            (Kind::Red, 1),
            (Kind::Red, 1),
            (Kind::Error, 1),
        ]
    );
    let report = Report { entries };
    assert_eq!((report.errors(), report.warnings()), (5, 4));
    let j = report.json();
    assert_eq!(j["errors"], 5);
    assert_eq!(j["entries"][6]["kind"], "red");
    assert_eq!(
        j["entries"][6]["text"],
        "Flux: a hook failed (PlayerSpawn):\ngamemodes/hl2rp/plugins/a/sv_hooks.lua:9: bad argument #1 to 'IsValid'\n  1. fn - gamemodes/hl2rp/plugins/a/sv_hooks.lua:9\n  from gamemodes/hl2rp/packages/flux/lib/hooks.lua:40"
    );
}

#[test]
fn warnings_need_a_tag_or_a_line_and_a_column() {
    let warnings = |log: &str| {
        report::scan(log)
            .into_iter()
            .filter(|e| e.kind == Kind::Warning)
            .count()
    };
    assert_eq!(warnings("lua_shared: x\n#NL: y\nf.lua:1:2: warning: z"), 3);
    assert_eq!(
        warnings("lua_shared:x\nf.lua:1: warning: z\n:1:2: warning: z"),
        0
    );
    assert_eq!(warnings("f.lua:1:2:  warning: z\nf.lua:1:x: warning: z"), 0);
    assert_eq!(warnings("a:b:1:2: warning: z\n C:1:2: warning: z"), 1);
    assert_eq!(
        warnings(
            "lua_shared: development (FLUX_ENV)\n#lua_shared: production (default)\nlua_shared: a changed gamemode file runs again: x"
        ),
        0
    );
}

#[test]
fn a_clean_log_says_so() {
    let report = Report::of("Starting\r\nBoot complete in 1 second(s)\r\n");
    assert!(report.is_clean());
    assert_eq!(report.render(), "No Lua errors or lua_shared warnings.\n");
}

#[test]
fn boot_lines_or_the_end_of_the_log() {
    let log = fixture("boot.log");
    let boot = Boot::of(&log, || unreachable!("it booted"));
    assert!(boot.booted());
    assert_eq!(
        boot.render(),
        "Starting the \"hl2rp\" schema in the development environment, database adapter: sqlite\nBoot complete in 1.125 second(s)\n\n"
    );
    let lines: Vec<String> = (1..=40).map(|i| format!("line {i}\r\n\r\n")).collect();
    let failed = Boot::of(&lines.concat(), || "the server stopped".into());
    assert!(!failed.booted());
    assert_eq!(failed.tail.len(), 30);
    assert_eq!(failed.tail[0], "line 11");
    let text = failed.render();
    assert!(
        text.starts_with(
            "Flux did not boot: the server stopped. The last lines of the log:\nline 11\nline 12\n"
        ),
        "{text}"
    );
    assert!(text.ends_with("line 40\n\n"), "{text}");
    assert_eq!(failed.json()["booted"], false);
}

#[test]
fn seconds_print_as_percent_g() {
    assert_eq!(super::seconds(300.0), "300");
    assert_eq!(super::seconds(2.5), "2.5");
    assert_eq!(super::seconds(0.0), "0");
}

/// What the console printed in a real server: the echo of the typed lines, the answer
/// with its colors, and the marker followed by a space.
const ANSWERED: &str = "lua_run print(1+1)\r\necho MARKER_X\r\n> print(1+1)...\r\n\x1b[38;2;156;241;255m2\x1b[39m\x1b[38;2;156;241;255m\r\n\x1b[39mMARKER_X \r\n";
const FAILED: &str = "lua_run error(\"boom\")\r\necho MARKER_X\r\n> error(\"boom\")...\r\n\x1b[38;2;156;241;255m\r\n[ERROR] lua_run:1: boom\r\n  1. error - [C]:-1\r\n   2. unknown - lua_run:1\r\n\r\n\x1b[39mMARKER_X \r\n";
const UNKNOWN: &str =
    "no_such_cmd_x\r\necho MARKER_X\r\nUnknown command \"no_such_cmd_x\"\r\nMARKER_X \r\n";

#[test]
fn the_answer_is_what_the_console_printed_between_the_echo_and_the_marker() {
    assert_eq!(
        console::answer(ANSWERED, "lua_run print(1+1)", "MARKER_X"),
        ["> print(1+1)...", "2"]
    );
    assert_eq!(
        console::answer(FAILED, "lua_run error(\"boom\")", "MARKER_X"),
        [
            "> error(\"boom\")...",
            "",
            "[ERROR] lua_run:1: boom",
            "  1. error - [C]:-1",
            "   2. unknown - lua_run:1"
        ]
    );
    assert_eq!(
        console::answer(UNKNOWN, "no_such_cmd_x", "MARKER_X"),
        ["Unknown command \"no_such_cmd_x\""]
    );
    let late = format!("{UNKNOWN}a callback answers\r\n\r\n");
    assert_eq!(
        console::answer(&late, "no_such_cmd_x", "MARKER_X"),
        ["Unknown command \"no_such_cmd_x\"", "a callback answers"],
        "what comes after the marker is part of the answer"
    );
    assert_eq!(
        console::answer("echo MARKER_X\r\nstatus\r\nx\r\n", "status", "MARKER_X"),
        ["echo MARKER_X", "x"],
        "the echoes are taken in order"
    );
}

#[test]
fn the_marker_is_a_line_of_its_own() {
    assert!(console::has_marker(ANSWERED, "MARKER_X"));
    assert!(!console::has_marker(
        "lua_run x\r\necho MARKER_X\r\n",
        "MARKER_X"
    ));
    assert!(!console::has_marker("MARKER_X", "MARKER"));
    let a = console::marker();
    let b = console::marker();
    assert_ne!(a, b);
    assert!(a.starts_with("fpkg_server_") && a.len() == 12 + 32, "{a}");
    assert_eq!(console::input("status", &a), format!("status\necho {a}\n"));
}

#[test]
fn reading_stops_after_the_marker_and_a_quiet_spell_or_at_the_deadline() {
    let t0 = Instant::now();
    let s = Duration::from_secs;
    let ms = Duration::from_millis;
    let mut r = Reading::new(t0, s(15), s(1));
    assert!(!r.done(t0 + s(5)), "no marker yet");
    r.output(t0 + s(2), false);
    assert!(!r.done(t0 + s(4)));
    r.output(t0 + s(3), true);
    assert_eq!(r.marked_at, Some(t0 + s(3)));
    assert!(!r.done(t0 + ms(3500)));
    r.output(t0 + ms(3800), false);
    assert_eq!(r.marked_at, Some(t0 + s(3)), "the first marker counts");
    assert!(!r.done(t0 + ms(4700)));
    assert!(r.done(t0 + ms(4800)));
    let never = Reading::new(t0, s(15), s(1));
    assert!(never.done(t0 + s(15)));
}

#[test]
fn multiplexed_frames_are_taken_whole() {
    let frame = |kind: u8, payload: &[u8]| {
        let mut f = vec![kind, 0, 0, 0];
        f.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        f.extend_from_slice(payload);
        f
    };
    let mut stream = frame(1, b"hello ");
    stream.extend(frame(2, b"world\n"));
    let mut out = Vec::new();
    let mut raw = stream[..10].to_vec();
    console::demultiplex(&mut raw, &mut out);
    assert!(out.is_empty());
    raw.extend_from_slice(&stream[10..20]);
    console::demultiplex(&mut raw, &mut out);
    assert_eq!(out, b"hello ");
    raw.extend_from_slice(&stream[20..]);
    console::demultiplex(&mut raw, &mut out);
    assert_eq!(out, b"hello world\n");
    assert!(raw.is_empty());
}

#[test]
fn the_head_of_the_attach_answer() {
    let raw = console::parse_head(
        "HTTP/1.1 101 UPGRADED\r\nContent-Type: application/vnd.docker.raw-stream\r\nConnection: Upgrade",
    );
    assert!(raw.upgraded && !raw.multiplexed);
    let mux = console::parse_head(
        "HTTP/1.1 101 UPGRADED\r\ncontent-type: application/vnd.docker.multiplexed-stream",
    );
    assert!(mux.upgraded && mux.multiplexed);
    let refused = console::parse_head("HTTP/1.1 404 Not Found\r\nContent-Type: text/plain");
    assert!(!refused.upgraded);
    assert_eq!(refused.status, "HTTP/1.1 404 Not Found");
}

#[test]
fn log_lines_lose_escapes_and_carriage_returns() {
    assert_eq!(
        log_line(b"\x1b[39m\x1b[38;2;0;255;100mBoot complete in 1 second(s)\r"),
        "Boot complete in 1 second(s)"
    );
    assert_eq!(log_line(b"a\rb \xff"), "ab \u{fffd}");
}

#[test]
fn stack_names() {
    assert_eq!(default_stack("hl2rp"), "fpkg-hl2rp");
    assert_eq!(default_stack("My.RP"), "fpkg-my-rp");
    assert_eq!(stack_problem("flux-fpkgdev"), None);
    assert_eq!(stack_problem("0_a-b"), None);
    assert!(stack_problem("").is_some());
    assert!(stack_problem("-x").is_some());
    assert!(stack_problem("Flux").is_some());
    assert!(stack_problem("a b").is_some());
    let mut config = Config::default();
    assert_eq!(
        stack_name(None, &config, Some("hl2rp")).unwrap(),
        "fpkg-hl2rp"
    );
    config.server.stack = Some("flux-agent".into());
    assert_eq!(
        stack_name(None, &config, Some("hl2rp")).unwrap(),
        "flux-agent"
    );
    assert_eq!(
        stack_name(Some("flux-ar"), &config, None).unwrap(),
        "flux-ar"
    );
    let e = stack_name(Some("Bad"), &config, None).unwrap_err();
    assert_eq!(crate::cmd::exit_code(&e), crate::EXIT_HUMAN);
    config.server.stack = None;
    let e = stack_name(None, &config, None).unwrap_err();
    assert!(e.to_string().contains("--stack"), "{e}");
}

/// `fpkg server <args>` as clap parses it.
fn parse(args: &[&str]) -> Result<(Cli, ServerCmd), clap::Error> {
    let mut all = vec!["fpkg", "server"];
    all.extend_from_slice(args);
    let mut cli = Cli::try_parse_from(all)?;
    match std::mem::replace(&mut cli.cmd, Cmd::List) {
        Cmd::Server { action } => Ok((cli, action)),
        other => panic!("not a server command: {other:?}"),
    }
}

fn start(args: &[&str]) -> ServerStart {
    match parse(args).unwrap().1 {
        ServerCmd::Up { start } | ServerCmd::Check { start } => start,
        other => panic!("{other:?}"),
    }
}

#[test]
fn arguments() {
    let s = start(&["up"]);
    assert_eq!(
        (s.stack.stack, s.db, s.port, s.timeout),
        (None, None, None, 300.0)
    );
    let s = start(&[
        "check",
        "--db",
        "mariadb",
        "--stack",
        "flux-fpkgdev",
        "--port",
        "27125",
        "--timeout",
        "2.5",
        "--workshop-collection",
        "",
        "--map",
        "rp_city24_v2",
        "--flux",
        "../flux-ce",
    ]);
    assert_eq!(s.db.as_deref(), Some("mariadb"));
    assert_eq!(s.stack.stack.as_deref(), Some("flux-fpkgdev"));
    assert_eq!((s.port, s.timeout), (Some(27125), 2.5));
    assert_eq!(s.workshop_collection.as_deref(), Some(""));
    assert_eq!(s.map.as_deref(), Some("rp_city24_v2"));
    assert_eq!(s.flux.as_deref(), Some(Path::new("../flux-ce")));
    assert!(parse(&["up", "--db", "pg"]).is_err());
    assert!(parse(&["up", "--timeout", "-1"]).is_err());
    assert!(parse(&["up", "--timeout", "inf"]).is_err());
    assert!(parse(&["up", "--port", "70000"]).is_err());
    assert!(parse(&["up", "extra"]).is_err());
    assert!(parse(&[]).is_err());

    let (cli, cmd) = parse(&[
        "console", "--idle", "3", "lua_run", "print(1)", "-v", "--stack", "x",
    ])
    .unwrap();
    assert!(!cli.verbose, "words after the command are the command's");
    match cmd {
        ServerCmd::Console {
            stack,
            idle,
            command,
        } => {
            assert_eq!((stack.stack, idle), (None, 3.0));
            assert_eq!(command, ["lua_run", "print(1)", "-v", "--stack", "x"]);
        }
        other => panic!("{other:?}"),
    }
    assert!(parse(&["console"]).is_err());
    let (_, cmd) = parse(&["console", "--stack", "x", "status"]).unwrap();
    assert!(matches!(cmd, ServerCmd::Console { idle, .. } if idle == 1.0));
    let (cli, _) = parse(&["--json", "errors"]).unwrap();
    assert!(cli.json, "global flags go before the action too");

    match parse(&["logs", "-f", "--tail", "50", "--timestamps"])
        .unwrap()
        .1
    {
        ServerCmd::Logs { follow, args, .. } => {
            assert!(follow);
            assert_eq!(args, ["--tail", "50", "--timestamps"]);
        }
        other => panic!("{other:?}"),
    }
    match parse(&["build", "--no-cache-filter", "lua_shared"])
        .unwrap()
        .1
    {
        ServerCmd::Build { flux, args } => {
            assert_eq!(flux, None);
            assert_eq!(args, ["--no-cache-filter", "lua_shared"]);
        }
        other => panic!("{other:?}"),
    }
    match parse(&["down", "--volumes", "--stack", "flux-ar"])
        .unwrap()
        .1
    {
        ServerCmd::Down { stack, volumes } => {
            assert!(volumes);
            assert_eq!(stack.stack.as_deref(), Some("flux-ar"));
        }
        other => panic!("{other:?}"),
    }
    match parse(&["wait", "--timeout", "60"]).unwrap().1 {
        ServerCmd::Wait { timeout, .. } => assert_eq!(timeout, 60.0),
        other => panic!("{other:?}"),
    }
    let (cli, _) = parse(&["up", "--env", "production"]).unwrap();
    assert_eq!(cli.env, Some(Env::Production));
}

#[test]
fn settings_come_from_flags_then_configuration_then_defaults() {
    let mut config = Config::default();
    let defaults = Settings::resolve(&start(&["up"]), None, &config, "hl2rp").unwrap();
    assert_eq!(
        defaults,
        Settings {
            stack: "fpkg-hl2rp".into(),
            port: DEFAULT_PORT,
            map: None,
            workshop_collection: None,
            db: "sqlite".into(),
            env: Env::Development,
        }
    );
    config.server.stack = Some("mine".into());
    config.server.port = Some(27200);
    config.server.map = Some("rp_city24_v2".into());
    config.server.workshop_collection = Some(String::new());
    config.server.db = Some("postgres".into());
    config.server.env = Some("test".into());
    let configured = Settings::resolve(&start(&["up"]), None, &config, "hl2rp").unwrap();
    assert_eq!(
        configured,
        Settings {
            stack: "mine".into(),
            port: 27200,
            map: Some("rp_city24_v2".into()),
            workshop_collection: Some(String::new()),
            db: "postgres".into(),
            env: Env::Test,
        }
    );
    let flagged = Settings::resolve(
        &start(&[
            "up",
            "--stack",
            "flux-fpkgdev",
            "--port",
            "27125",
            "--db",
            "mariadb",
            "--map",
            "gm_flatgrass",
            "--workshop-collection",
            "123",
        ]),
        Some(Env::Production),
        &config,
        "hl2rp",
    )
    .unwrap();
    assert_eq!(
        flagged,
        Settings {
            stack: "flux-fpkgdev".into(),
            port: 27125,
            map: Some("gm_flatgrass".into()),
            workshop_collection: Some("123".into()),
            db: "mariadb".into(),
            env: Env::Production,
        }
    );
    config.server.db = Some("pg".into());
    let e = Settings::resolve(&start(&["up"]), None, &config, "hl2rp").unwrap_err();
    assert!(e.to_string().contains("sqlite, postgres, mariadb"), "{e}");
    config.server.db = None;
    config.server.env = Some("staging".into());
    assert!(Settings::resolve(&start(&["up"]), None, &config, "hl2rp").is_err());
    config.server.env = None;
    assert!(Settings::resolve(&start(&["up", "--port", "0"]), None, &config, "hl2rp").is_err());
}

#[test]
fn compose_gets_the_project_and_the_settings() {
    let settings = Settings {
        stack: "flux-fpkgdev".into(),
        port: 27125,
        map: None,
        workshop_collection: Some(String::new()),
        db: "postgres".into(),
        env: Env::Development,
    };
    let env = compose_env("hl2rp", Path::new("/src/hl2rp"), &settings);
    assert_eq!(
        env,
        [
            ("FLUX_PROJECT", Some("hl2rp".to_string())),
            ("FLUX_PROJECT_PATH", Some("/src/hl2rp".to_string())),
            ("FLUX_SCHEMA", Some("hl2rp".to_string())),
            ("FLUX_SCHEMA_PATH", Some("/src/hl2rp".to_string())),
            ("FLUX_PORT", Some("27125".to_string())),
            ("FLUX_ENV", Some("development".to_string())),
            ("FLUX_MAP", None),
            ("FLUX_WORKSHOP_COLLECTION", Some(String::new())),
        ]
    );
    assert_eq!(
        env.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        COMPOSE_VARIABLES
    );
    assert_eq!(up_args("sqlite"), ["up", "-d"]);
    assert_eq!(up_args("postgres"), ["--profile", "postgres", "up", "-d"]);
    assert_eq!(up_args("mariadb"), ["--profile", "mariadb", "up", "-d"]);

    let t = tempfile::tempdir().unwrap();
    let flux = t.path();
    let args = compose_args("s", flux, "quiet");
    let file = flux.join(COMPOSE_FILE).display().to_string();
    let dir = flux.display().to_string();
    assert_eq!(
        args,
        [
            "compose",
            "--progress",
            "quiet",
            "-p",
            "s",
            "--project-directory",
            dir.as_str(),
            "-f",
            file.as_str(),
            "-f",
            "-"
        ]
    );
    std::fs::write(flux.join(COMPOSE_OVERRIDE), "services: {}\n").unwrap();
    let args = compose_args("s", flux, "auto");
    let local = flux.join(COMPOSE_OVERRIDE).display().to_string();
    assert_eq!(&args[9..], ["-f", local.as_str(), "-f", "-"]);
}

#[test]
fn the_override_mounts_the_packages_and_labels_the_stack() {
    let mounts = vec![
        Mount {
            id: "gmsv_file".into(),
            source: "/src/gmsv_file".into(),
        },
        Mount {
            id: "odd".into(),
            source: "/src/$HOME/\"quoted\" dir".into(),
        },
    ];
    let labels = [
        (LABEL_PROJECT, "/src/hl2rp".to_string()),
        (LABEL_FLUX, "/src/flux-ce".to_string()),
        (LABEL_DB, "sqlite".to_string()),
    ];
    assert_eq!(
        override_file("hl2rp", &mounts, &labels),
        r#"services:
  flux:
    labels:
      dev.fluxpkg.project: "/src/hl2rp"
      dev.fluxpkg.flux: "/src/flux-ce"
      dev.fluxpkg.db: "sqlite"
    volumes:
      - sqlite:/home/steam/sqlite
      - type: bind
        source: "/src/gmsv_file"
        target: "/home/steam/flux_server/garrysmod/gamemodes/hl2rp/packages/gmsv_file"
      - type: bind
        source: "/src/$$HOME/\"quoted\" dir"
        target: "/home/steam/flux_server/garrysmod/gamemodes/hl2rp/packages/odd"
networks:
  default:
    labels:
      dev.fluxpkg.project: "/src/hl2rp"
volumes:
  sqlite:
"#
    );
    assert_eq!(
        override_file("flux", &[], &[]),
        "services:\n  flux:\n    volumes:\n      - sqlite:/home/steam/sqlite\nvolumes:\n  sqlite:\n"
    );
}

#[cfg(unix)]
#[test]
fn package_mounts_resolve_links_and_folders() {
    use std::os::unix::fs::symlink;
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let project_dir = root.join("rp");
    let packages = project_dir.join("packages");
    std::fs::create_dir_all(&packages).unwrap();
    std::fs::write(project_dir.join("packagespec.lua"), "").unwrap();
    std::fs::write(project_dir.join("rp.txt"), "\"rp\" {}\n").unwrap();
    let checkout = root.join("gmsv_file");
    std::fs::create_dir_all(&checkout).unwrap();
    symlink("../../gmsv_file", packages.join("gmsv_file")).unwrap();
    symlink("../../flux-ce", packages.join("flux")).unwrap();
    std::fs::create_dir_all(packages.join("cable")).unwrap();
    std::fs::create_dir_all(packages.join(".fpkg-tmp-link-x")).unwrap();
    std::fs::write(packages.join(".fpkg-files.toml"), "").unwrap();
    std::fs::write(packages.join("README"), "").unwrap();
    let project = Project::at(&project_dir).unwrap();
    assert_eq!(
        package_mounts(&project).unwrap(),
        [
            Mount {
                id: "cable".into(),
                source: packages.join("cable"),
            },
            Mount {
                id: "gmsv_file".into(),
                source: checkout.clone(),
            },
        ],
        "flux, hidden entries and files are left out; links resolve"
    );
    symlink("../../nowhere", packages.join("gone")).unwrap();
    let e = package_mounts(&project).unwrap_err();
    assert_eq!(crate::cmd::exit_code(&e), crate::EXIT_HUMAN);
    let message = e.to_string();
    assert!(
        message.contains("packages/gone of") && message.contains("../../nowhere"),
        "{message}"
    );
    std::fs::remove_file(packages.join("gone")).unwrap();
    std::fs::write(root.join("file"), "").unwrap();
    symlink("../../file", packages.join("file")).unwrap();
    assert!(package_mounts(&project).is_err(), "a link to a file");
}

#[test]
fn inspect_output_and_who_owns_a_stack() {
    let container = serde_json::json!({
        "Id": "abc",
        "Name": "/flux-fpkgdev-flux-1",
        "State": { "Running": true, "Status": "running", "StartedAt": "2026-12-03T11:40:12.52429151Z" },
        "Config": { "Labels": {
            "com.docker.compose.project": "flux-fpkgdev",
            "com.docker.compose.service": "flux",
            "dev.fluxpkg.project": "/src/hl2rp"
        } },
        "HostConfig": { "PortBindings": { "27015/tcp": [{ "HostIp": "", "HostPort": "27125" }] } }
    });
    let network = serde_json::json!({
        "Id": "def",
        "Name": "flux-fpkgdev_default",
        "Labels": { "com.docker.compose.project": "flux-fpkgdev" }
    });
    let c = Resource::from_inspect(&container);
    let n = Resource::from_inspect(&network);
    let state = c.container.clone().unwrap();
    assert!(state.running);
    assert_eq!(state.started_at, "2026-12-03T11:40:12.52429151Z");
    assert_eq!(state.port.as_deref(), Some("27125"));
    assert_eq!(c.service(), Some("flux"));
    assert!(n.container.is_none());
    assert_eq!(n.labels.len(), 1);

    assert_eq!(Stack::default().owner(), Owner::Nobody);
    let ours = Stack {
        containers: vec![c.clone()],
        networks: vec![n.clone()],
    };
    assert_eq!(ours.owner(), Owner::Fpkg("/src/hl2rp".into()));
    assert_eq!(ours.server().map(|s| s.id.as_str()), Some("abc"));
    let mut by_hand = c.clone();
    by_hand.labels.remove(LABEL_PROJECT);
    let theirs = Stack {
        containers: vec![by_hand],
        networks: vec![n.clone()],
    };
    assert_eq!(theirs.owner(), Owner::Other);
    let mut labeled = n.clone();
    labeled
        .labels
        .insert(LABEL_PROJECT.into(), "/src/hl2rp".into());
    let only_network = Stack {
        containers: Vec::new(),
        networks: vec![labeled],
    };
    assert_eq!(
        only_network.owner(),
        Owner::Fpkg("/src/hl2rp".into()),
        "a stack whose server container never came up is known by its network"
    );
    assert!(only_network.server().is_none());
}
