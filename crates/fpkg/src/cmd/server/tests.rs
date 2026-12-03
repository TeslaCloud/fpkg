use std::path::Path;
use std::time::{Duration, Instant};

use clap::Parser;
use fpkg_core::config::Config;
use fpkg_core::spec::Env;

use super::console::{self, Reading};
use super::docker::{self, ComposeModel, Owner, Published, Resource, Stack};
use super::report::{self, Boot, Kind, Report};
use super::*;
use crate::{Cli, Cmd, Database, ServerCmd};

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
        "Starting the \"hl2rp\" project in the development environment, database adapter: sqlite\nBoot complete in 1.125 second(s)\n\n"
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
        console::answer(ANSWERED, "lua_run print(1+1)", "MARKER_X", true),
        ["> print(1+1)...", "2"]
    );
    assert_eq!(
        console::answer(FAILED, "lua_run error(\"boom\")", "MARKER_X", true),
        [
            "> error(\"boom\")...",
            "",
            "[ERROR] lua_run:1: boom",
            "  1. error - [C]:-1",
            "   2. unknown - lua_run:1"
        ]
    );
    assert_eq!(
        console::answer(UNKNOWN, "no_such_cmd_x", "MARKER_X", true),
        ["Unknown command \"no_such_cmd_x\""]
    );
    let late = format!("{UNKNOWN}a callback answers\r\n\r\n");
    assert_eq!(
        console::answer(&late, "no_such_cmd_x", "MARKER_X", true),
        ["Unknown command \"no_such_cmd_x\"", "a callback answers"],
        "what comes after the marker is part of the answer"
    );
    assert_eq!(
        console::answer(
            "echo MARKER_X\r\nstatus\r\nx\r\n",
            "status",
            "MARKER_X",
            true
        ),
        ["echo MARKER_X", "x"],
        "the echoes are taken in order"
    );
    assert_eq!(
        console::answer(
            "status\nhostname: x\nMARKER_X\n",
            "status",
            "MARKER_X",
            false
        ),
        ["status", "hostname: x"],
        "without a terminal nothing is echoed, and an answer line equal to the command stays"
    );
}

#[test]
fn a_console_command_is_one_line_without_control_characters() {
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        console_command(&words(&["lua_run", "print(1)"])).unwrap(),
        "lua_run print(1)"
    );
    assert_eq!(console_command(&words(&["  status "])).unwrap(), "status");
    for bad in [
        &[][..],
        &["  "][..],
        &["a\nb"][..],
        &["a\rb"][..],
        &["\x03"][..],
        &["x\x10\x11"][..],
        &["\x1b[A"][..],
    ] {
        let e = console_command(&words(bad)).unwrap_err();
        assert_eq!(crate::cmd::exit_code(&e), crate::EXIT_HUMAN, "{bad:?}");
    }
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
    let a = default_stack("hl2rp", Path::new("/src/hl2rp"));
    let b = default_stack("hl2rp", Path::new("/src/agents/hl2rp"));
    assert!(
        a.starts_with("fpkg-hl2rp-") && a.len() == "fpkg-hl2rp-".len() + 8,
        "{a}"
    );
    assert_ne!(a, b, "each checkout has a stack of its own");
    assert_eq!(
        a,
        default_stack("hl2rp", Path::new("/src/hl2rp")),
        "and keeps it"
    );
    assert_eq!(
        default_stack("hl2rp", Path::new("/x")),
        format!("fpkg-hl2rp-{}", &fpkg_core::sha256_hex(b"/x")[..8])
    );
    assert!(default_stack("My.RP", Path::new("/x")).starts_with("fpkg-my-rp-"));
    assert_eq!(stack_problem(&a), None);
    assert_eq!(stack_problem("flux-fpkgdev"), None);
    assert_eq!(stack_problem("0_a-b"), None);
    assert!(stack_problem("").is_some());
    assert!(stack_problem("-x").is_some());
    assert!(stack_problem("Flux").is_some());
    assert!(stack_problem("a b").is_some());
    let mut config = Config::default();
    let hl2rp = project("/src/hl2rp", true);
    assert_eq!(stack_name(None, &config, Some(&hl2rp)).unwrap(), a);
    assert!(
        stack_name(None, &config, Some(&project("/src/pkg", false))).is_err(),
        "a project that is not a gamemode names no stack"
    );
    config.server.stack = Some("flux-agent".into());
    assert_eq!(
        stack_name(None, &config, Some(&hl2rp)).unwrap(),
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

/// A project at `root` without looking at the disk.
fn project(root: &str, gamemode: bool) -> Project {
    let root = PathBuf::from(root);
    Project {
        given_root: root.clone(),
        id: root.file_name().unwrap().to_string_lossy().into_owned(),
        root,
        gamemode,
        server: None,
        current_package: None,
    }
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
        ServerCmd::Up { start } | ServerCmd::Check { start } | ServerCmd::Config { start } => start,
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
    assert_eq!(s.db, Some(Database::Mariadb));
    assert_eq!(s.stack.stack.as_deref(), Some("flux-fpkgdev"));
    assert_eq!((s.port, s.timeout), (Some(27125), 2.5));
    assert_eq!(s.workshop_collection.as_deref(), Some(""));
    assert_eq!(s.map.as_deref(), Some("rp_city24_v2"));
    assert_eq!(s.flux.as_deref(), Some(Path::new("../flux-ce")));
    assert!(parse(&["up", "--db", "pg"]).is_err());
    assert_eq!(
        start(&["config", "--db", "postgres"]).db,
        Some(Database::Postgres)
    );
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
    let hl2rp = project("/src/hl2rp", true);
    let defaults = Settings::resolve(&start(&["up"]), None, &config, &hl2rp).unwrap();
    assert_eq!(
        defaults,
        Settings {
            stack: default_stack("hl2rp", Path::new("/src/hl2rp")),
            port: None,
            map: None,
            workshop_collection: None,
            db: Database::Sqlite,
            env: Env::Development,
        }
    );
    config.server.stack = Some("mine".into());
    config.server.port = Some(" 27200".into());
    config.server.map = Some("rp_city24_v2".into());
    config.server.workshop_collection = Some(String::new());
    config.server.db = Some("Postgres".into());
    config.server.env = Some("test".into());
    let configured = Settings::resolve(&start(&["up"]), None, &config, &hl2rp).unwrap();
    assert_eq!(
        configured,
        Settings {
            stack: "mine".into(),
            port: Some(27200),
            map: Some("rp_city24_v2".into()),
            workshop_collection: Some(String::new()),
            db: Database::Postgres,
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
        &hl2rp,
    )
    .unwrap();
    assert_eq!(
        flagged,
        Settings {
            stack: "flux-fpkgdev".into(),
            port: Some(27125),
            map: Some("gm_flatgrass".into()),
            workshop_collection: Some("123".into()),
            db: Database::Mariadb,
            env: Env::Production,
        }
    );
    let resolve =
        |config: &Config, args: &[&str]| Settings::resolve(&start(args), None, config, &hl2rp);
    config.server.db = Some("pg".into());
    let e = resolve(&config, &["up"]).unwrap_err();
    assert!(e.to_string().contains("sqlite, postgres, mariadb"), "{e}");
    assert!(
        resolve(&config, &["up", "--db", "sqlite"]).is_ok(),
        "a flag passes over a wrong setting"
    );
    config.server.db = None;
    config.server.env = Some("staging".into());
    assert!(resolve(&config, &["up"]).is_err());
    config.server.env = None;
    assert!(resolve(&config, &["up", "--port", "0"]).is_err());
    for bad in ["0", "70000", "x", "27115.5", "true"] {
        config.server.port = Some(bad.into());
        let e = resolve(&config, &["up"]).unwrap_err();
        assert!(e.to_string().contains("not a port"), "{bad}: {e}");
    }
    assert!(resolve(&config, &["up", "--port", "27125"]).is_ok());
}

#[test]
fn the_port_is_the_one_set_else_the_old_one_else_the_first_free_one() {
    let published = |port: u16, stack: Option<&str>| Published {
        port,
        stack: stack.map(str::to_string),
        container: format!("c{port}"),
    };
    let others = [
        published(27115, Some("flux-agent")),
        published(27116, None),
        published(27117, Some("mine")),
    ];
    assert_eq!(pick_port("mine", None, None, &[]).unwrap(), DEFAULT_PORT);
    assert_eq!(
        pick_port("mine", None, None, &others).unwrap(),
        27117,
        "the port of the stack being replaced is free for it"
    );
    assert_eq!(
        pick_port("mine", None, Some(27200), &others).unwrap(),
        27200
    );
    assert_eq!(
        pick_port("mine", None, Some(27115), &others).unwrap(),
        27117,
        "an old port that another stack took is not taken back"
    );
    assert_eq!(
        pick_port("mine", Some(27300), None, &others).unwrap(),
        27300
    );
    let e = pick_port("mine", Some(27115), None, &others).unwrap_err();
    assert_eq!(crate::cmd::exit_code(&e), crate::EXIT_HUMAN);
    assert!(
        e.to_string()
            .contains("port 27115 is published by the stack flux-agent (container c27115)"),
        "{e}"
    );
    let e = pick_port("mine", Some(27116), None, &others).unwrap_err();
    assert!(e.to_string().contains("the container c27116"), "{e}");
    let all: Vec<Published> = (DEFAULT_PORT..DEFAULT_PORT + 100)
        .map(|p| published(p, Some("x")))
        .collect();
    assert!(pick_port("mine", None, None, &all).is_err());
}

#[test]
fn published_ports_from_docker_ps() {
    assert_eq!(
        docker::host_ports(
            "0.0.0.0:27115->27015/udp, [::]:27115->27015/udp, 0.0.0.0:27115->27015/tcp, 27016/tcp"
        )
        .into_iter()
        .collect::<Vec<_>>(),
        [27115]
    );
    assert_eq!(
        docker::host_ports("127.0.0.1:8000-8002->8000-8002/tcp")
            .into_iter()
            .collect::<Vec<_>>(),
        [8000, 8001, 8002]
    );
    assert!(docker::host_ports("").is_empty());
    assert!(docker::host_ports("0.0.0.0:x->1/tcp, :->").is_empty());
    let found = docker::parse_published(
        "flux-agent\tflux-agent-flux-1\t0.0.0.0:27115->27015/udp, 0.0.0.0:27115->27015/tcp\n\tlonely\t0.0.0.0:5432->5432/tcp\nbroken line\n",
    );
    assert_eq!(
        found,
        [
            Published {
                port: 27115,
                stack: Some("flux-agent".into()),
                container: "flux-agent-flux-1".into()
            },
            Published {
                port: 5432,
                stack: None,
                container: "lonely".into()
            },
        ]
    );
}

#[test]
fn each_checkout_has_an_image_of_its_own() {
    let flux = Path::new("/src/flux-ce");
    let hash = &fpkg_core::sha256_hex(b"/src/flux-ce")[..8];
    assert_eq!(
        image_tag(Some("flux-dev"), flux),
        format!("flux-dev:fpkg-{hash}")
    );
    assert_eq!(
        image_tag(Some("flux-dev:latest"), flux),
        format!("flux-dev:fpkg-{hash}")
    );
    assert_eq!(
        image_tag(Some("registry:5000/flux/dev"), flux),
        format!("registry:5000/flux/dev:fpkg-{hash}")
    );
    assert_eq!(
        image_tag(Some("flux-dev@sha256:abc"), flux),
        format!("flux-dev:fpkg-{hash}")
    );
    assert_eq!(image_tag(None, flux), format!("flux-dev:fpkg-{hash}"));
    assert_ne!(
        image_tag(None, flux),
        image_tag(None, Path::new("/src/wt/flux-ce"))
    );
}

#[test]
fn the_files_an_image_is_built_from() {
    let t = tempfile::tempdir().unwrap();
    let checkout = |name: &str| {
        let context = t.path().join(name);
        std::fs::create_dir_all(context.join("docker/sqlite")).unwrap();
        std::fs::write(context.join("Dockerfile.dev"), "FROM x\n").unwrap();
        std::fs::write(context.join("docker/entrypoint.sh"), "#!/bin/sh\n").unwrap();
        docker::BuildModel {
            context,
            dockerfile: "Dockerfile.dev".into(),
        }
    };
    let a = checkout("a");
    let b = checkout("b");
    let hash = inputs_hash(&a);
    assert_eq!(hash.len(), 64);
    assert_eq!(inputs_hash(&b), hash, "the same files in another checkout");
    std::fs::write(b.context.join("docker/sqlite/x.db"), "rows").unwrap();
    assert_eq!(inputs_hash(&b), hash, "only the files directly in docker/");
    std::fs::write(b.context.join("docker/entrypoint.sh"), "#!/bin/bash\n").unwrap();
    assert_ne!(inputs_hash(&b), hash, "another entry point");
    std::fs::write(b.context.join("docker/entrypoint.sh"), "#!/bin/sh\n").unwrap();
    std::fs::rename(
        b.context.join("docker/entrypoint.sh"),
        b.context.join("docker/start.sh"),
    )
    .unwrap();
    assert_ne!(inputs_hash(&b), hash, "a file of another name");
    std::fs::remove_file(a.context.join("Dockerfile.dev")).unwrap();
    assert_ne!(inputs_hash(&a), hash, "no Dockerfile");
}

#[cfg(unix)]
#[test]
fn a_docker_call_that_takes_too_long() {
    let mut c = std::process::Command::new("sleep");
    c.arg("10");
    let t = Instant::now();
    let limit = docker::Limit {
        time: Duration::from_secs(1),
        ..docker::REMOVAL
    };
    let e = docker::run_command(c, "volume rm", limit).unwrap_err();
    assert!(t.elapsed() < Duration::from_secs(5));
    assert_eq!(
        e.to_string(),
        "docker volume rm did not finish within 1s: Docker may still be doing it"
    );
}

#[test]
fn compose_gets_the_project_and_the_settings() {
    let settings = Settings {
        stack: "flux-fpkgdev".into(),
        port: None,
        map: None,
        workshop_collection: Some(String::new()),
        db: Database::Postgres,
        env: Env::Development,
    };
    let env = compose_env("hl2rp", Path::new("/src/hl2rp"), &settings, 27125);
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
    assert_eq!(up_args(Database::Sqlite), ["up", "-d"]);
    assert_eq!(
        up_args(Database::Postgres),
        ["--profile", "postgres", "up", "-d"]
    );
    assert_eq!(
        up_args(Database::Mariadb),
        ["--profile", "mariadb", "up", "-d"]
    );

    let t = tempfile::tempdir().unwrap();
    let flux = t.path();
    let args = compose_args("s", flux, "quiet", true);
    assert_eq!(&args[..5], ["compose", "--progress", "quiet", "-p", "s"]);
    assert_eq!(&args[args.len() - 2..], ["-f", "-"]);
    assert!(!compose_args("s", flux, "quiet", false).contains(&"-".to_string()));
    std::fs::write(flux.join(COMPOSE_OVERRIDE), "services: {}\n").unwrap();
    let args = compose_args("s", flux, "auto", true);
    let local = flux.join(COMPOSE_OVERRIDE).display().to_string();
    assert_eq!(&args[9..], ["-f", local.as_str(), "-f", "-"]);
}

/// What `docker compose config --format json` prints for the compose file of flux-ce,
/// cut down.
fn model() -> ComposeModel {
    ComposeModel::parse(&serde_json::json!({
        "name": "flux-fpkgdev",
        "services": {
            "flux": {
                "build": { "context": "/src/flux-ce", "dockerfile": "Dockerfile.dev" },
                "image": "flux-dev",
                "ports": [{ "published": "27125", "target": 27015, "protocol": "udp" }]
            },
            "postgres": { "image": "postgres:18.7", "profiles": ["postgres"] },
            "mariadb": { "image": "mariadb:11.8", "profiles": ["mariadb"] }
        },
        "networks": { "default": { "name": "flux-fpkgdev_default" } },
        "volumes": {
            "data": { "name": "flux-fpkgdev_data" },
            "workshop": { "name": "flux-fpkgdev_workshop" },
            "postgres": { "name": "flux-fpkgdev_postgres" },
            "mariadb": { "name": "flux-fpkgdev_mariadb" },
            "shared": { "name": "elsewhere", "external": true }
        }
    }))
}

#[test]
fn the_compose_model() {
    let m = model();
    assert_eq!(m.volumes, ["data", "mariadb", "postgres", "workshop"]);
    assert_eq!(m.networks, ["default"]);
    let flux = &m.services["flux"];
    assert_eq!(flux.image.as_deref(), Some("flux-dev"));
    assert_eq!(
        flux.build
            .as_ref()
            .map(|b| (b.context.clone(), b.dockerfile.clone())),
        Some((PathBuf::from("/src/flux-ce"), "Dockerfile.dev".into()))
    );
    let started = |db: &str| {
        m.started(db)
            .into_iter()
            .map(|(n, _)| n.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(started("sqlite"), ["flux"]);
    assert_eq!(started("postgres"), ["flux", "postgres"]);
    assert_eq!(started("mariadb"), ["flux", "mariadb"]);
}

#[test]
fn the_override_labels_everything_and_mounts_the_packages() {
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
    let m = model();
    let image = Image {
        tag: "flux-dev:fpkg-12345678".into(),
        inputs: "abc".into(),
    };
    let text = override_file(&Overlay {
        gamemode: "hl2rp",
        root: Path::new("/src/hl2rp"),
        flux: Path::new("/src/flux-ce"),
        db: Database::Postgres,
        mounts: &mounts,
        image: Some(&image),
        model: &m,
    });
    let label = "    labels:\n      dev.fluxpkg.project: \"/src/hl2rp\"\n";
    for section in [
        "\n  \"postgres\":\n",
        "\n  \"mariadb\":\n",
        "networks:\n  \"default\":\n",
        "\n  \"data\":\n",
        "\n  \"workshop\":\n",
        "\n  \"sqlite\":\n",
    ] {
        assert!(
            text.contains(&format!("{section}{label}")),
            "{section:?} is labelled in\n{text}"
        );
    }
    assert!(
        !text.contains("\"shared\""),
        "an external volume is not the stack's"
    );
    assert!(text.starts_with(
        "services:\n  flux:\n    image: \"flux-dev:fpkg-12345678\"\n    build:\n      labels:\n        dev.fluxpkg.flux: \"/src/flux-ce\"\n        dev.fluxpkg.inputs: \"abc\"\n    labels:\n      dev.fluxpkg.project: \"/src/hl2rp\"\n      dev.fluxpkg.flux: \"/src/flux-ce\"\n      dev.fluxpkg.db: \"postgres\"\n    volumes:\n      - sqlite:/home/steam/sqlite\n"
    ), "{text}");
    assert!(text.contains(
        "      - type: bind\n        source: \"/src/$$HOME/\\\"quoted\\\" dir\"\n        target: \"/home/steam/flux_server/garrysmod/gamemodes/hl2rp/packages/odd\"\n"
    ), "{text}");
    assert!(
        build_override(&image, Path::new("/src/flux-ce")).starts_with(
            "services:\n  flux:\n    image: \"flux-dev:fpkg-12345678\"\n    build:\n      labels:\n        dev.fluxpkg.flux: \"/src/flux-ce\"\n        dev.fluxpkg.inputs: \"abc\"\n"
        ),
        "build labels the image as up does"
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
        "Labels": { "com.docker.compose.project": "flux-fpkgdev", "dev.fluxpkg.project": "/src/hl2rp" }
    });
    let volume = serde_json::json!({
        "Name": "flux-fpkgdev_data",
        "Labels": { "com.docker.compose.project": "flux-fpkgdev" }
    });
    let c = Resource::from_inspect(&container);
    let n = Resource::from_inspect(&network);
    let v = Resource::from_inspect(&volume);
    let state = c.container.clone().unwrap();
    assert!(state.running);
    assert_eq!(state.started_at, "2026-12-03T11:40:12.52429151Z");
    assert_eq!(state.port.as_deref(), Some("27125"));
    assert_eq!(c.service(), Some("flux"));
    assert!(n.container.is_none());
    assert_eq!((v.id.as_str(), v.project()), ("flux-fpkgdev_data", None));

    let stack = |containers: Vec<Resource>, networks: Vec<Resource>| Stack {
        containers,
        networks,
        volumes: Vec::new(),
    };
    assert_eq!(Stack::default().owner(), Owner::Nobody);
    let only_volumes = Stack {
        volumes: vec![v.clone()],
        ..Stack::default()
    };
    assert_eq!(only_volumes.owner(), Owner::Nobody);
    assert_eq!(only_volumes.foreign_volumes().len(), 1);
    assert!(only_volumes.fpkg_volumes().is_empty());
    let ours = stack(vec![c.clone()], vec![n.clone()]);
    assert_eq!(ours.owner(), Owner::Fpkg("/src/hl2rp".into()));
    assert_eq!(ours.server().map(|s| s.id.as_str()), Some("abc"));
    let mut by_hand = n.clone();
    by_hand.labels.remove(LABEL_PROJECT);
    assert_eq!(
        stack(vec![c.clone()], vec![by_hand]).owner(),
        Owner::Other,
        "one resource without the label makes the stack someone else's"
    );
    let mut elsewhere = n.clone();
    elsewhere
        .labels
        .insert(LABEL_PROJECT.into(), "/src/other".into());
    assert_eq!(
        stack(vec![c.clone()], vec![elsewhere]).owner(),
        Owner::Other
    );
    assert_eq!(
        stack(Vec::new(), vec![n.clone()]).owner(),
        Owner::Fpkg("/src/hl2rp".into()),
        "a stack whose server container never came up is known by its network"
    );
    let mut one_off = c.clone();
    one_off.id = "run".into();
    one_off
        .labels
        .insert("com.docker.compose.oneoff".into(), "True".into());
    let with_run = stack(vec![one_off.clone(), c.clone()], vec![]);
    assert_eq!(with_run.server().map(|s| s.id.as_str()), Some("abc"));
    assert!(stack(vec![one_off], vec![]).server().is_none());
}

#[cfg(unix)]
mod console_socket {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixListener;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    use super::super::console::{self, Console, Outcome, Reading};

    /// A stand-in for the attach endpoint of the Docker API: it answers the request with
    /// `head`, reads the typed lines, then writes each of `replies` (after a pause when it
    /// is empty) and closes the connection when `close`.
    fn docker(
        head: &'static str,
        replies: Vec<Vec<u8>>,
        close: bool,
    ) -> (tempfile::TempDir, PathBuf, std::thread::JoinHandle<String>) {
        let t = tempfile::tempdir().unwrap();
        let path = t.path().join("docker.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut seen = Vec::new();
            let mut chunk = [0u8; 4096];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    return String::new();
                }
                seen.extend_from_slice(&chunk[..n]);
            }
            let request = String::from_utf8_lossy(&seen).into_owned();
            s.write_all(head.as_bytes()).unwrap();
            let mut typed = Vec::new();
            while typed.iter().filter(|b| **b == b'\n').count() < 2 {
                let n = s.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    return request;
                }
                typed.extend_from_slice(&chunk[..n]);
            }
            for reply in replies {
                if reply.is_empty() {
                    std::thread::sleep(Duration::from_millis(150));
                } else {
                    s.write_all(&reply).unwrap();
                    s.flush().unwrap();
                }
            }
            if !close {
                std::thread::sleep(Duration::from_millis(1500));
            }
            format!("{request}{}", String::from_utf8_lossy(&typed))
        });
        (t, path, handle)
    }

    const RAW: &str = "HTTP/1.1 101 UPGRADED\r\nContent-Type: application/vnd.docker.raw-stream\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n";
    const MUX: &str = "HTTP/1.1 101 UPGRADED\r\nContent-Type: application/vnd.docker.multiplexed-stream\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n";

    fn reading(within: u64, idle: u64) -> Reading {
        Reading::new(
            Instant::now(),
            Duration::from_millis(within),
            Duration::from_millis(idle),
        )
    }

    fn frame(payload: &[u8]) -> Vec<u8> {
        let mut f = vec![1, 0, 0, 0];
        f.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    #[test]
    fn a_terminal_echoes_and_answers_before_and_after_the_marker() {
        let (_t, path, server) = docker(
            RAW,
            vec![
                b"status\r\necho MARK\r\nhostname: x\r\n".to_vec(),
                b"MA".to_vec(),
                b"RK \r\n".to_vec(),
                Vec::new(),
                b"from a callback\r\n".to_vec(),
            ],
            false,
        );
        let mut c = Console::attach(path.to_str().unwrap(), "abc").unwrap();
        assert!(!c.multiplexed);
        let outcome = c
            .run(
                &console::input("status", "MARK"),
                "MARK",
                reading(5000, 400),
            )
            .unwrap();
        assert_eq!(outcome, Outcome::Answered);
        let output = String::from_utf8_lossy(&c.output).into_owned();
        assert_eq!(
            console::answer(&output, "status", "MARK", true),
            ["hostname: x", "from a callback"]
        );
        let seen = server.join().unwrap();
        assert!(
            seen.starts_with(
                "POST /containers/abc/attach?stream=1&stdin=1&stdout=1&stderr=1 HTTP/1.1\r\n"
            ),
            "{seen}"
        );
        assert!(seen.ends_with("\r\n\r\nstatus\necho MARK\n"), "{seen}");
    }

    #[test]
    fn a_multiplexed_stream_has_no_echo() {
        let mut stream = frame(b"status\nhost");
        stream.extend(frame(b"name: x\nMAR"));
        stream.extend(frame(b"K\n"));
        let (first, rest) = stream.split_at(5);
        let (_t, path, server) = docker(MUX, vec![first.to_vec(), rest.to_vec()], false);
        let mut c = Console::attach(path.to_str().unwrap(), "abc").unwrap();
        assert!(c.multiplexed);
        let outcome = c
            .run(
                &console::input("status", "MARK"),
                "MARK",
                reading(5000, 200),
            )
            .unwrap();
        assert_eq!(outcome, Outcome::Answered);
        let output = String::from_utf8_lossy(&c.output).into_owned();
        assert_eq!(
            console::answer(&output, "status", "MARK", false),
            ["status", "hostname: x"]
        );
        server.join().unwrap();
    }

    #[test]
    fn a_console_that_closes_or_stays_silent() {
        let (_t, path, server) = docker(RAW, vec![b"status\r\n".to_vec()], true);
        let mut c = Console::attach(path.to_str().unwrap(), "abc").unwrap();
        let outcome = c
            .run(
                &console::input("status", "MARK"),
                "MARK",
                reading(5000, 200),
            )
            .unwrap();
        assert_eq!(outcome, Outcome::Closed);
        server.join().unwrap();

        let (_t, path, server) = docker(RAW, vec![b"status\r\n".to_vec()], false);
        let mut c = Console::attach(path.to_str().unwrap(), "abc").unwrap();
        let started = Instant::now();
        let outcome = c
            .run(&console::input("status", "MARK"), "MARK", reading(300, 200))
            .unwrap();
        assert_eq!(outcome, Outcome::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));
        server.join().unwrap();
    }

    #[test]
    fn a_refused_attach() {
        let (_t, path, server) = docker(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\n\r\nno such container",
            Vec::new(),
            true,
        );
        let e = Console::attach(path.to_str().unwrap(), "gone")
            .err()
            .unwrap();
        assert!(e.to_string().contains("404 Not Found"), "{e}");
        server.join().unwrap();
    }
}
