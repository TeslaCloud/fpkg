//! `fpkg server`: the development server of a gamemode project, a Garry's Mod server in
//! Docker run by the `docker-compose.yml` of the project's flux checkout, with the
//! project and its packages mounted from where they resolve on the host.
//!
//! Each stack is a Docker Compose project of its own (`--stack`), named after the project
//! and its directory unless it is named, so that several run side by side. fpkg labels
//! every container, network and volume of a stack it starts with the project directory,
//! and never stops, replaces, types into or deletes what lacks that label: a stack
//! started by hand stays as it is, and so do volumes fpkg did not create.

mod console;
mod docker;
mod report;
mod signals;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use clap::ValueEnum;
use fpkg_core::config::Config;
use fpkg_core::project::{self, Marker, PACKAGES_DIR, Project, ProjectError};
use fpkg_core::spec::Env;
use serde_json::{Value, json};

use super::{Ctx, Exit, exit, exit_silent};
use crate::output::table;
use crate::{Database, EXIT_FAILURE, EXIT_HUMAN, ServerCmd, ServerStack, ServerStart};

use docker::{ComposeModel, Kind, METADATA, Owner, Published, REMOVAL, Resource, Stack};
use report::{Boot, Report};

/// The compose file of a flux checkout, and the override Compose merges in after it.
const COMPOSE_FILE: &str = "docker-compose.yml";
const COMPOSE_OVERRIDE: &str = "docker-compose.override.yml";
/// The service of the server in the compose file.
const SERVICE: &str = "flux";
/// The image of the server when the compose file names none, and the repository of the
/// image fpkg builds for each checkout.
const DEFAULT_IMAGE: &str = "flux-dev";
/// The first port on the host that a stack takes unless one is set, so that a stack does
/// not take 27015, where a server started by hand is, and how many ports from it fpkg
/// tries.
pub const DEFAULT_PORT: u16 = 27115;
const PORT_RANGE: u16 = 100;
/// Where the gamemodes are in the container.
const GAMEMODES: &str = "/home/steam/flux_server/garrysmod/gamemodes";
/// How long Flux has to be quiet after the boot line before the boot counts as done.
const SETTLE: Duration = Duration::from_secs(5);
/// The exit code after Ctrl+C or SIGTERM, as a shell gives it.
const EXIT_INTERRUPTED: u8 = 130;
/// The name of the Compose project of `fpkg server build`, which only labels the image.
const BUILD_STACK: &str = "fpkg-build";

/// The labels fpkg puts on what it creates: the project directory on every container,
/// network and volume of a stack, the flux checkout and the database on the server
/// container, and the flux checkout on the image it builds, with `LABEL_INPUTS`.
pub const LABEL_PROJECT: &str = "dev.fluxpkg.project";
pub const LABEL_FLUX: &str = "dev.fluxpkg.flux";
pub const LABEL_DB: &str = "dev.fluxpkg.db";
/// The label of the image fpkg builds for a checkout that holds the hash of the files it is
/// built from (`inputs_hash`).
pub const LABEL_INPUTS: &str = "dev.fluxpkg.inputs";
/// The labels of Docker Compose that name the project and the service of a resource, and
/// mark a container that `docker compose run` made.
const COMPOSE_PROJECT: &str = "com.docker.compose.project";
const COMPOSE_SERVICE: &str = "com.docker.compose.service";
const COMPOSE_ONEOFF: &str = "com.docker.compose.oneoff";

/// The variables of the compose file that fpkg sets from the project and its settings.
/// One that a setting leaves unset is taken out of the environment of Compose, so that
/// only the `.env` file of the flux checkout and the defaults of the compose file apply.
pub const COMPOSE_VARIABLES: [&str; 6] = [
    "FLUX_PROJECT",
    "FLUX_PROJECT_PATH",
    "FLUX_PORT",
    "FLUX_ENV",
    "FLUX_MAP",
    "FLUX_WORKSHOP_COLLECTION",
];

/// The variables of the `flux-server` script, which fpkg does not read, with what takes
/// their place. Each that is set is named in a warning.
pub const IGNORED_VARIABLES: [(&str, &str); 8] = [
    ("FLUX_SERVER_PROJECT", "--stack <name> or FPKG_SERVER_STACK"),
    ("FLUX_CE", "--flux <dir>, or fpkg link <dir> in the project"),
    ("FLUX_PORT", "--port <port> or FPKG_SERVER_PORT"),
    ("FLUX_MAP", "--map <map> or FPKG_SERVER_MAP"),
    ("FLUX_ENV", "fpkg --env <env> or FPKG_SERVER_ENV"),
    (
        "FLUX_WORKSHOP_COLLECTION",
        "--workshop-collection <id> or FPKG_SERVER_WORKSHOP_COLLECTION",
    ),
    (
        "FLUX_PROJECT",
        "the gamemode is the project's; --project <dir> names it",
    ),
    ("FLUX_PROJECT_PATH", "--project <dir>"),
];

pub fn run(ctx: &Ctx, action: ServerCmd) -> Result<()> {
    if ctx.server_flag.is_some() {
        ctx.out.warn(
            "--server names the Garry's Mod server folder of install and the tasks, which fpkg server does not use",
        );
    }
    if !matches!(action, ServerCmd::List) {
        warn_ignored(ctx);
    }
    match action {
        ServerCmd::Up { start } => up(ctx, &start, false),
        ServerCmd::Check { start } => up(ctx, &start, true),
        ServerCmd::Config { start } => config(ctx, &start),
        ServerCmd::Wait { stack, timeout } => {
            let (t, s) = read_target(ctx, &stack)?;
            status(wait(ctx, &t.name, &s, timeout, None)?)
        }
        ServerCmd::Errors { stack } => {
            let (t, s) = read_target(ctx, &stack)?;
            errors(ctx, &t.name, &s)
        }
        ServerCmd::Logs {
            stack,
            follow,
            args,
        } => {
            let (t, s) = read_target(ctx, &stack)?;
            logs(ctx, &t.name, &s, follow, &args)
        }
        ServerCmd::Console {
            stack,
            idle,
            command,
        } => console(ctx, &target(ctx, &stack)?, idle, &command),
        ServerCmd::Down { stack, volumes } => down(ctx, &target(ctx, &stack)?, volumes),
        ServerCmd::Build { flux, args } => build(ctx, flux.as_deref(), &args),
        ServerCmd::List => list(ctx),
    }
}

/// Warns of each variable of the `flux-server` script that is set.
fn warn_ignored(ctx: &Ctx) {
    for (name, instead) in IGNORED_VARIABLES {
        if std::env::var_os(name).is_some() {
            ctx.out.warn(&format!(
                "{name} is set, and fpkg server does not read it: {instead}"
            ));
        }
    }
}

/// Exit 1, without a message, for a boot that failed or a log with errors.
fn status(code: u8) -> Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(exit_silent(code))
    }
}

/// What the settings of a stack are. `port` is `None` when no flag or setting gives one,
/// and `up` chooses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub stack: String,
    pub port: Option<u16>,
    pub map: Option<String>,
    pub workshop_collection: Option<String>,
    pub db: Database,
    pub env: Env,
}

impl Settings {
    /// The settings from the flags, else the configuration, else the defaults.
    pub fn resolve(
        start: &ServerStart,
        env_flag: Option<Env>,
        config: &Config,
        project: &Project,
    ) -> Result<Settings> {
        let server = &config.server;
        let stack = stack_name(start.stack.stack.as_deref(), config, Some(project))?;
        let port = match start.port {
            Some(0) => return Err(exit(EXIT_HUMAN, "the port of the server cannot be 0")),
            Some(port) => Some(port),
            None => server.port.as_deref().map(configured_port).transpose()?,
        };
        let db = match (start.db, &server.db) {
            (Some(db), _) => db,
            (None, Some(name)) => Database::from_str(name.trim(), true).map_err(|_| {
                let names: Vec<&str> = Database::value_variants()
                    .iter()
                    .map(|d| d.as_str())
                    .collect();
                exit(
                    EXIT_HUMAN,
                    format!(
                        "[server] db is '{name}'; the database is one of {}",
                        names.join(", ")
                    ),
                )
            })?,
            (None, None) => Database::Sqlite,
        };
        let env = match (env_flag, &server.env) {
            (Some(env), _) => env,
            (None, Some(name)) => name
                .parse()
                .map_err(|e: String| exit(EXIT_HUMAN, format!("[server] env: {e}")))?,
            (None, None) => Env::Development,
        };
        Ok(Settings {
            stack,
            port,
            map: start.map.clone().or_else(|| server.map.clone()),
            workshop_collection: start
                .workshop_collection
                .clone()
                .or_else(|| server.workshop_collection.clone()),
            db,
            env,
        })
    }
}

/// The port of `[server] port` or `FPKG_SERVER_PORT`.
fn configured_port(text: &str) -> Result<u16> {
    text.trim()
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| {
            exit(
                EXIT_HUMAN,
                format!("[server] port (or FPKG_SERVER_PORT) is '{text}', which is not a port from 1 to 65535"),
            )
        })
}

/// The stack: `--stack`, else `[server] stack`, else the default of a gamemode project.
pub fn stack_name(
    flag: Option<&str>,
    config: &Config,
    project: Option<&Project>,
) -> Result<String> {
    let name = match (flag, &config.server.stack, project.filter(|p| p.gamemode)) {
        (Some(name), _, _) => name.to_string(),
        (None, Some(name), _) => name.clone(),
        (None, None, Some(p)) => default_stack(&p.id, &p.root),
        (None, None, None) => {
            return Err(exit(
                EXIT_HUMAN,
                "no gamemode project here to name the stack after: run it in the project, pass --project <dir>, or name the stack with --stack",
            ));
        }
    };
    if let Some(problem) = stack_problem(&name) {
        return Err(exit(
            EXIT_HUMAN,
            format!("'{name}' cannot name a stack: {problem}"),
        ));
    }
    Ok(name)
}

/// `fpkg-<id>-<hash>`: the id with what a Compose project name cannot have replaced, and
/// the first 8 hexadecimal digits of the SHA-256 of the project directory, so that each
/// checkout of a project has a stack of its own.
pub fn default_stack(id: &str, root: &Path) -> String {
    let id: String = id
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    format!("fpkg-{id}-{}", short_hash(root))
}

/// The first 8 hexadecimal digits of the SHA-256 of a path.
fn short_hash(path: &Path) -> String {
    let mut hash = fpkg_core::sha256_hex(path.as_os_str().as_encoded_bytes());
    hash.truncate(8);
    hash
}

/// What keeps `name` from being a Compose project name: lowercase letters, digits, dashes
/// and underscores, starting with a letter or a digit.
pub fn stack_problem(name: &str) -> Option<&'static str> {
    let Some(first) = name.chars().next() else {
        return Some("it is empty");
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return Some("it has to start with a lowercase letter or a digit");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    {
        return Some("it may hold only lowercase letters, digits, dashes and underscores");
    }
    None
}

/// The stack a command other than `up` works on.
struct Target {
    name: String,
    /// Whether `--stack` named it.
    explicit: bool,
    /// The project here, if there is one.
    project: Option<Project>,
}

/// Whether a project error is only that there is no project here.
fn no_project(e: &anyhow::Error) -> bool {
    e.downcast_ref::<ProjectError>()
        .is_some_and(|pe| matches!(pe, ProjectError::NotFound(_)))
}

/// The stack a command that reads, stops or types into it works on. A stack that is named
/// needs no project.
fn target(ctx: &Ctx, flag: &ServerStack) -> Result<Target> {
    let project = match ctx.project() {
        Ok(p) => Some(p),
        Err(e) if ctx.project_flag.is_none() && no_project(&e) => None,
        Err(e) => return Err(e),
    };
    let config = ctx.config(project.as_ref())?;
    let name = stack_name(flag.stack.as_deref(), &config, project.as_ref())?;
    Ok(Target {
        name,
        explicit: flag.stack.is_some(),
        project,
    })
}

/// The stack of a reading command, after a line that names the project it runs.
fn read_target(ctx: &Ctx, flag: &ServerStack) -> Result<(Target, Stack)> {
    let t = target(ctx, flag)?;
    let stack = Stack::of(ctx, &t.name)?;
    match stack.owner() {
        Owner::Fpkg(root) => {
            let here = t.project.as_ref().map(|p| p.root.as_path());
            if here.is_some_and(|h| h != root) {
                ctx.out.warn(&format!(
                    "the stack {} runs {}, not this project ({})",
                    t.name,
                    root.display(),
                    here.unwrap_or(&root).display()
                ));
            } else {
                ctx.out
                    .note(&format!("the stack {} runs {}", t.name, root.display()));
            }
        }
        Owner::Other => ctx.out.note(&format!(
            "the stack {} was not started by fpkg server",
            t.name
        )),
        Owner::Nobody => {}
    }
    Ok((t, stack))
}

/// Refuses to act on a stack of another checkout unless `--stack` named it. `command` is
/// the command to run in that checkout instead, and `what` what `--stack` does here.
fn guard_checkout(t: &Target, root: &Path, command: &str, what: &str) -> Result<()> {
    let here = t.project.as_ref().map(|p| p.root.as_path());
    if t.explicit || here == Some(root) {
        return Ok(());
    }
    Err(exit(
        EXIT_HUMAN,
        format!(
            "the stack {} runs {}, {}: run fpkg server {command} in {}, or pass --stack {} to {what} anyway",
            t.name,
            root.display(),
            place(here),
            root.display(),
            t.name
        ),
    ))
}

/// `not this project (<dir>)`, or `and there is no project here`.
fn place(here: Option<&Path>) -> String {
    match here {
        Some(h) => format!("not this project ({})", h.display()),
        None => "and there is no project here".to_string(),
    }
}

/// The project, which has to be a gamemode.
fn gamemode_project(ctx: &Ctx) -> Result<Project> {
    let project = ctx.project()?;
    if !project.gamemode {
        return Err(exit(
            EXIT_HUMAN,
            format!(
                "{} is not a gamemode project (it has no gamemode <name>.txt), and the server runs one: run fpkg server in the gamemode project, or pass --project <dir>",
                project.root.display()
            ),
        ));
    }
    Ok(project)
}

/// The flux checkout the stack runs: `--flux`, else where `packages/flux` of the project
/// resolves. It has to have the compose file.
fn flux_checkout(project: Option<&Project>, flag: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = flag {
        let given = if dir.is_absolute() {
            dir.to_path_buf()
        } else {
            project::normalize(&super::cwd()?.join(dir))
        };
        let dir = given
            .canonicalize()
            .map_err(|e| exit(EXIT_HUMAN, format!("--flux {}: {e}", given.display())))?;
        if !dir.join(COMPOSE_FILE).is_file() {
            return Err(exit(
                EXIT_HUMAN,
                format!(
                    "--flux {}: there is no {COMPOSE_FILE} in it; name a checkout of flux-ce",
                    dir.display()
                ),
            ));
        }
        return Ok(dir);
    }
    let Some(project) = project else {
        return Err(exit(
            EXIT_HUMAN,
            "no project here to find flux in: run it in the project, pass --project <dir>, or name the checkout with --flux <dir>",
        ));
    };
    let link = project.package_dir("flux");
    let shown = format!("{PACKAGES_DIR}/flux of {}", project.root.display());
    if std::fs::symlink_metadata(&link).is_err() {
        return Err(exit(
            EXIT_HUMAN,
            format!(
                "there is no {shown}: link a checkout of flux-ce (fpkg link <dir>), or name one with --flux <dir>"
            ),
        ));
    }
    let dir = link.canonicalize().map_err(|_| {
        let target = project::read_link(&link).unwrap_or_default();
        exit(
            EXIT_HUMAN,
            format!(
                "{shown} links to {}, which does not exist: fpkg link --force <dir> points it at a checkout of flux-ce, or --flux <dir> names one",
                target.display()
            ),
        )
    })?;
    if !dir.join(COMPOSE_FILE).is_file() {
        let what = match Marker::read(&link).ok().flatten() {
            Some(m) if project::read_link(&link).is_none() => {
                format!("flux {} installed from {}", m.version, m.registry)
            }
            _ => dir.display().to_string(),
        };
        return Err(exit(
            EXIT_HUMAN,
            format!(
                "{shown} is {what}, which has no {COMPOSE_FILE}: the server needs a checkout of flux-ce (fpkg link <dir>, or --flux <dir>)"
            ),
        ));
    }
    Ok(dir)
}

/// A package folder of the project that the stack mounts at its place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub id: String,
    pub source: PathBuf,
}

/// Every entry of `packages/` but `flux` (the compose file mounts the flux checkout) and
/// hidden ones that is a folder or a link to one, with the folder it resolves to. A link
/// that leads nowhere is an error, since the server would miss the package.
pub fn package_mounts(project: &Project) -> Result<Vec<Mount>> {
    let dir = project.packages_dir();
    let mut mounts = Vec::new();
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(mounts),
        Err(e) => return Err(anyhow!("{}: {e}", dir.display())),
    };
    for entry in rd {
        let entry = entry.with_context(|| dir.display().to_string())?;
        let Ok(id) = entry.file_name().into_string() else {
            continue;
        };
        let path = entry.path();
        let link = project::read_link(&path);
        if id == "flux" || id.starts_with('.') || (link.is_none() && !path.is_dir()) {
            continue;
        }
        match path.canonicalize() {
            Ok(source) if source.is_dir() => mounts.push(Mount { id, source }),
            _ => {
                return Err(exit(
                    EXIT_HUMAN,
                    format!(
                        "{PACKAGES_DIR}/{id} of {} links to {}, which is not a folder: fpkg link --force <dir> --as {id} points it at a checkout, fpkg unlink {id} removes it",
                        project.root.display(),
                        link.unwrap_or_default().display()
                    ),
                ));
            }
        }
    }
    mounts.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(mounts)
}

/// A string for the override: a double-quoted YAML scalar, with `$` doubled so that
/// Compose does not interpolate it.
fn quoted(s: &str) -> String {
    serde_json::to_string(s)
        .unwrap_or_default()
        .replace('$', "$$")
}

/// What the override of a stack holds.
pub struct Overlay<'a> {
    /// The gamemode, and the project directory that labels everything.
    pub gamemode: &'a str,
    pub root: &'a Path,
    pub flux: &'a Path,
    pub db: Database,
    pub mounts: &'a [Mount],
    /// The image the server runs, when fpkg builds one for the checkout.
    pub image: Option<&'a Image>,
    /// The services, networks and volumes of the compose files, which all get the label.
    pub model: &'a ComposeModel,
}

/// The override that fpkg gives Compose after the compose files of the checkout: the
/// image of the checkout, the labels of every service, network and volume, the SQLite
/// database in a volume of the stack instead of the `docker/sqlite` folder of the
/// checkout, and every package of `mounts` at its place.
pub fn override_file(o: &Overlay) -> String {
    let root = quoted(&o.root.to_string_lossy());
    let flux = quoted(&o.flux.to_string_lossy());
    let mut s = String::from("services:\n  flux:\n");
    if let Some(image) = o.image {
        s.push_str(&image.section(o.flux));
    }
    s.push_str(&format!(
        "    labels:\n      {LABEL_PROJECT}: {root}\n      {LABEL_FLUX}: {flux}\n      {LABEL_DB}: {}\n",
        quoted(o.db.as_str())
    ));
    s.push_str("    volumes:\n      - sqlite:/home/steam/sqlite\n");
    for m in o.mounts {
        s.push_str(&format!(
            "      - type: bind\n        source: {}\n        target: {}\n",
            quoted(&m.source.to_string_lossy()),
            quoted(&format!(
                "{GAMEMODES}/{}/{PACKAGES_DIR}/{}",
                o.gamemode, m.id
            ))
        ));
    }
    for name in o.model.services.keys().filter(|n| *n != SERVICE) {
        s.push_str(&format!(
            "  {}:\n    labels:\n      {LABEL_PROJECT}: {root}\n",
            quoted(name)
        ));
    }
    let mut networks: BTreeSet<&str> = o.model.networks.iter().map(String::as_str).collect();
    networks.insert("default");
    s.push_str("networks:\n");
    for name in networks {
        s.push_str(&format!(
            "  {}:\n    labels:\n      {LABEL_PROJECT}: {root}\n",
            quoted(name)
        ));
    }
    let mut volumes: BTreeSet<&str> = o.model.volumes.iter().map(String::as_str).collect();
    volumes.insert("sqlite");
    s.push_str("volumes:\n");
    for name in volumes {
        s.push_str(&format!(
            "  {}:\n    labels:\n      {LABEL_PROJECT}: {root}\n",
            quoted(name)
        ));
    }
    s
}

/// The override of `fpkg server build`: the image of the checkout, with its labels.
pub fn build_override(image: &Image, flux: &Path) -> String {
    format!("services:\n  flux:\n{}", image.section(flux))
}

/// The image fpkg builds for a checkout, and the hash of the files it is built from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub tag: String,
    pub inputs: String,
}

impl Image {
    /// The image of the server of `model` for the checkout `flux`, when the compose file
    /// builds it.
    pub fn of(model: &ComposeModel, flux: &Path) -> Option<Image> {
        let service = model.services.get(SERVICE)?;
        let build = service.build.as_ref()?;
        Some(Image {
            tag: image_tag(service.image.as_deref(), flux),
            inputs: inputs_hash(build),
        })
    }

    /// The `image` and `build` keys of the server in an override: the tag, and the labels
    /// with the checkout and the hash of the files the image is built from.
    fn section(&self, flux: &Path) -> String {
        format!(
            "    image: {}\n    build:\n      labels:\n        {LABEL_FLUX}: {}\n        {LABEL_INPUTS}: {}\n",
            quoted(&self.tag),
            quoted(&flux.to_string_lossy()),
            quoted(&self.inputs)
        )
    }
}

/// The image fpkg builds for the checkout `flux`: the repository of the image the compose
/// file names (`flux-dev`), tagged `fpkg-` and the first 8 hexadecimal digits of the
/// SHA-256 of the checkout directory. Each checkout runs the image of its own Dockerfile
/// and entry point, and the image of the compose file stays as it is.
pub fn image_tag(named: Option<&str>, flux: &Path) -> String {
    let named = named.unwrap_or(DEFAULT_IMAGE);
    let named = named.split('@').next().unwrap_or(named);
    let repository = match named.rsplit_once(':') {
        Some((repository, tag)) if !tag.contains('/') => repository,
        _ => named,
    };
    format!("{repository}:fpkg-{}", short_hash(flux))
}

/// The variables of the compose file for the project at `root` with the gamemode `id`:
/// each with its value, or `None` to take it out of the environment.
pub fn compose_env(
    id: &str,
    root: &Path,
    s: &Settings,
    port: u16,
) -> Vec<(&'static str, Option<String>)> {
    let root = root.to_string_lossy().into_owned();
    vec![
        ("FLUX_PROJECT", Some(id.to_string())),
        ("FLUX_PROJECT_PATH", Some(root)),
        ("FLUX_PORT", Some(port.to_string())),
        ("FLUX_ENV", Some(s.env.as_str().to_string())),
        ("FLUX_MAP", s.map.clone()),
        ("FLUX_WORKSHOP_COLLECTION", s.workshop_collection.clone()),
    ]
}

/// The arguments of `docker compose` before its command, with the compose files of the
/// checkout `flux` and, with `overlay`, the override on standard input.
pub fn compose_args(stack: &str, flux: &Path, progress: &str, overlay: bool) -> Vec<String> {
    let mut args = vec![
        "compose".to_string(),
        "--progress".into(),
        progress.into(),
        "-p".into(),
        stack.into(),
        "--project-directory".into(),
        flux.to_string_lossy().into_owned(),
        "-f".into(),
        flux.join(COMPOSE_FILE).to_string_lossy().into_owned(),
    ];
    let local = flux.join(COMPOSE_OVERRIDE);
    if local.is_file() {
        args.push("-f".into());
        args.push(local.to_string_lossy().into_owned());
    }
    if overlay {
        args.push("-f".into());
        args.push("-".into());
    }
    args
}

/// The arguments of `docker compose up` that start the stack on `db`.
pub fn up_args(db: Database) -> Vec<String> {
    let mut args = Vec::new();
    if db != Database::Sqlite {
        args.push("--profile".to_string());
        args.push(db.as_str().to_string());
    }
    args.push("up".into());
    args.push("-d".into());
    args
}

/// `docker compose` for the stack `stack` of the checkout `flux`, with the variables
/// `env` set or taken out and `COMPOSE_PROFILES` set empty, so that neither the shell nor
/// the `.env` file of the checkout adds a profile to the one `--db` picks.
struct Compose<'a> {
    stack: &'a str,
    flux: &'a Path,
    env: &'a [(&'a str, Option<String>)],
}

impl Compose<'_> {
    fn command(
        &self,
        ctx: &Ctx,
        args: &[String],
        progress: &str,
        overlay: bool,
    ) -> std::process::Command {
        let mut all = compose_args(self.stack, self.flux, progress, overlay);
        all.extend(args.iter().cloned());
        let mut c = docker::command(ctx, &all);
        c.current_dir(self.flux).env("COMPOSE_PROFILES", "");
        for (key, value) in self.env {
            match value {
                Some(v) => c.env(key, v),
                None => c.env_remove(key),
            };
        }
        c
    }

    /// Runs `docker compose` with the override `overlay` on standard input, until it is
    /// done. Its output goes to standard error, so that standard output keeps only what
    /// fpkg reports, unless `to_stdout`.
    fn run(
        &self,
        ctx: &Ctx,
        overlay: &str,
        args: &[String],
        progress: &str,
        to_stdout: bool,
    ) -> Result<()> {
        let mut c = self.command(ctx, args, progress, true);
        c.stdin(Stdio::piped());
        if !to_stdout {
            c.stdout(Stdio::from(std::io::stderr()));
        }
        ctx.out.verbose(&format!("override:\n{overlay}"));
        let mut child = c.spawn().map_err(docker::spawn_error)?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(overlay.as_bytes())?;
        }
        let code = docker::wait_interruptible(&mut child)?;
        if !code.success() {
            let what = args
                .iter()
                .find(|a| !a.starts_with('-') && Database::from_str(a, false).is_err())
                .map_or("", String::as_str);
            return Err(exit(
                EXIT_FAILURE,
                format!(
                    "docker compose {what} failed ({})",
                    docker::status_text(code)
                ),
            ));
        }
        Ok(())
    }

    /// The services, networks and volumes the compose files define, with every profile,
    /// as Compose resolves them.
    fn model(&self, ctx: &Ctx) -> Result<ComposeModel> {
        let args: Vec<String> = ["--profile", "*", "config", "--format", "json"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut c = self.command(ctx, &args, "quiet", false);
        c.stdin(Stdio::null());
        let out = docker::run_command(c, "compose config", METADATA)?;
        if !out.status.success() {
            return Err(docker::failed("compose config", &out));
        }
        let v: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| anyhow!("docker compose config printed what fpkg cannot read: {e}"))?;
        let model = ComposeModel::parse(&v);
        if !model.services.contains_key(SERVICE) {
            return Err(exit(
                EXIT_HUMAN,
                format!(
                    "the compose files of {} have no service {SERVICE}, which runs the server",
                    self.flux.display()
                ),
            ));
        }
        Ok(model)
    }
}

/// Everything `up`, `check` and `config` work out before they touch Docker's state.
struct Plan {
    project: Project,
    settings: Settings,
    flux: PathBuf,
    mounts: Vec<Mount>,
    stack: Stack,
    port: u16,
    model: ComposeModel,
    image: Option<Image>,
}

impl Plan {
    /// The plan of `up` and `check`, or with `show` of `config`, which starts nothing and
    /// so only warns of a port it could not start the stack on.
    fn new(ctx: &Ctx, start: &ServerStart, show: bool) -> Result<Plan> {
        let project = gamemode_project(ctx)?;
        let config = ctx.config(Some(&project))?;
        let settings = Settings::resolve(start, ctx.env_flag, &config, &project)?;
        let flux = flux_checkout(Some(&project), start.flux.as_deref())?;
        let mounts = package_mounts(&project)?;
        let stack = Stack::of(ctx, &settings.stack)?;
        let port = choose_port(ctx, &settings, &stack, show)?;
        let env = compose_env(&project.id, &project.root, &settings, port);
        let model = Compose {
            stack: &settings.stack,
            flux: &flux,
            env: &env,
        }
        .model(ctx)?;
        let image = Image::of(&model, &flux);
        Ok(Plan {
            project,
            settings,
            flux,
            mounts,
            stack,
            port,
            model,
            image,
        })
    }

    fn env(&self) -> Vec<(&'static str, Option<String>)> {
        compose_env(
            &self.project.id,
            &self.project.root,
            &self.settings,
            self.port,
        )
    }

    /// Runs `docker compose` for the stack with the override.
    fn compose(&self, ctx: &Ctx, args: &[String], progress: &str, to_stdout: bool) -> Result<()> {
        let env = self.env();
        Compose {
            stack: &self.settings.stack,
            flux: &self.flux,
            env: &env,
        }
        .run(ctx, &self.overlay(), args, progress, to_stdout)
    }

    fn overlay(&self) -> String {
        override_file(&Overlay {
            gamemode: &self.project.id,
            root: &self.project.root,
            flux: &self.flux,
            db: self.settings.db,
            mounts: &self.mounts,
            image: self.image.as_ref(),
            model: &self.model,
        })
    }
}

/// The port of the stack: the one set, which no other stack may publish, else the one the
/// stack had, else the first from `DEFAULT_PORT` that no running container publishes, so
/// that stacks with default settings run side by side.
/// With `show`, a port the stack cannot have is a warning, and the port it names is used.
fn choose_port(ctx: &Ctx, settings: &Settings, stack: &Stack, show: bool) -> Result<u16> {
    let published = docker::published_ports(ctx)?;
    let previous = stack
        .server()
        .and_then(|s| s.container.as_ref()?.port.as_deref()?.parse::<u16>().ok());
    match pick_port(&settings.stack, settings.port, previous, &published) {
        Err(e) if show => {
            let port = settings.port.or(previous).unwrap_or(DEFAULT_PORT);
            ctx.out.warn(&format!(
                "{e}; up would stop there, and this shows the stack on port {port}"
            ));
            Ok(port)
        }
        chosen => chosen,
    }
}

/// `choose_port` from what Docker said.
pub fn pick_port(
    stack: &str,
    set: Option<u16>,
    previous: Option<u16>,
    published: &[Published],
) -> Result<u16> {
    let held = |port: u16| {
        published
            .iter()
            .find(|p| p.port == port && p.stack.as_deref() != Some(stack))
    };
    if let Some(port) = set {
        return match held(port) {
            Some(p) => Err(exit(
                EXIT_HUMAN,
                format!(
                    "port {port} is published by {}: choose another --port",
                    holder(p)
                ),
            )),
            None => Ok(port),
        };
    }
    previous
        .into_iter()
        .chain(DEFAULT_PORT..DEFAULT_PORT.saturating_add(PORT_RANGE))
        .find(|port| held(*port).is_none())
        .ok_or_else(|| {
            exit(
                EXIT_FAILURE,
                format!(
                    "containers publish every port from {DEFAULT_PORT} to {}: choose one with --port",
                    DEFAULT_PORT.saturating_add(PORT_RANGE - 1)
                ),
            )
        })
}

/// `the stack <name> (container <name>)`, or `the container <name>`.
fn holder(p: &Published) -> String {
    match &p.stack {
        Some(stack) => format!("the stack {stack} (container {})", p.container),
        None => format!("the container {}", p.container),
    }
}

/// Refuses a stack that `up` must not replace: one fpkg did not start, one that runs
/// another checkout, and one with volumes that fpkg did not create or created for another
/// checkout, which `up` would take over.
fn claim(name: &str, root: &Path, stack: &Stack) -> Result<()> {
    match stack.owner() {
        Owner::Other => return Err(not_ours(name, stack)),
        Owner::Fpkg(other) if other != root => {
            return Err(exit(
                EXIT_HUMAN,
                format!(
                    "the stack {name} runs {}, which is another checkout: choose another --stack",
                    other.display()
                ),
            ));
        }
        _ => {}
    }
    let foreign = names(&stack.foreign_volumes());
    if !foreign.is_empty() {
        return Err(exit(
            EXIT_HUMAN,
            format!(
                "the stack {name} has volumes that fpkg server did not create (flux-server or docker compose did): {foreign}. fpkg server does not take them over: to start {name} afresh, remove them with docker volume rm {foreign}, and what they hold is lost; to keep them, choose another --stack"
            ),
        ));
    }
    if let Some(other) = stack
        .fpkg_volumes()
        .iter()
        .filter_map(|v| v.project())
        .find(|p| p != root)
    {
        return Err(exit(
            EXIT_HUMAN,
            format!(
                "the volumes of the stack {name} were created for {}, which is another checkout: choose another --stack",
                other.display()
            ),
        ));
    }
    Ok(())
}

/// The ids of resources, joined by spaces.
fn names(resources: &[&Resource]) -> String {
    resources
        .iter()
        .map(|r| r.id.as_str())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The error for a stack that fpkg did not start, which may be someone else's, or that
/// holds containers `docker compose run` made without fpkg.
fn not_ours(name: &str, stack: &Stack) -> anyhow::Error {
    let one_offs = stack.stray_one_offs();
    if !one_offs.is_empty() {
        let ids: Vec<&str> = one_offs
            .iter()
            .map(|c| c.id.get(..12).unwrap_or(&c.id))
            .collect();
        let ids = ids.join(" ");
        return exit(
            EXIT_HUMAN,
            format!(
                "the stack {name} has containers that docker compose run made without fpkg server ({ids}), which leaves them as they are: once they are done, docker rm -f {ids} removes them; or choose another --stack"
            ),
        );
    }
    exit(
        EXIT_HUMAN,
        format!(
            "the stack {name} was not started by fpkg server, which leaves it as it is: choose another --stack. Only if the stack is yours and you no longer need it, docker compose -p {name} down removes it"
        ),
    )
}

/// The server container of the stack, which has to exist.
fn server_of<'a>(name: &str, stack: &'a Stack) -> Result<&'a Resource> {
    stack.server().ok_or_else(|| {
        exit(
            EXIT_FAILURE,
            format!("the stack {name} is not up (fpkg server up starts it)"),
        )
    })
}

/// When the server container started, for `docker logs --since`.
fn started_at(c: &Resource) -> String {
    c.container
        .as_ref()
        .map(|s| s.started_at.clone())
        .unwrap_or_default()
}

/// Whether the container runs now.
fn running(ctx: &Ctx, id: &str) -> bool {
    docker::inspect(ctx, Kind::Container, &[id.to_string()])
        .ok()
        .and_then(|v| v.into_iter().next())
        .and_then(|r| r.container)
        .is_some_and(|s| s.running)
}

/// Creates the folders of the project that the compose file mounts over, as the user
/// that runs fpkg, so that Docker does not create them owned by root.
fn create_mount_points(project: &Project) -> Result<()> {
    for name in ["config", PACKAGES_DIR] {
        fs_err::create_dir_all(project.root.join(name))?;
    }
    Ok(())
}

/// Builds the image of the checkout when it has none, and pulls the images of the
/// database that are missing, with their progress on standard error, before the stack
/// starts and the time of the boot is counted. Warns when the image of the checkout was
/// built from other versions of its Dockerfile or the files beside its entry point.
fn prepare_images(ctx: &Ctx, plan: &Plan) -> Result<()> {
    if let Some(image) = &plan.image {
        match docker::image_label(ctx, &image.tag, LABEL_INPUTS)? {
            None => {
                ctx.out.status(
                    "Building",
                    &format!(
                        "{} from {} (each checkout runs an image of its own, and this one has none yet)",
                        image.tag,
                        plan.flux.display()
                    ),
                );
                plan.compose(
                    ctx,
                    &["build".to_string(), SERVICE.to_string()],
                    "auto",
                    false,
                )?;
            }
            Some(built) if built != image.inputs => {
                ctx.out.warn(&format!(
                    "the image {} was built from other versions of the Dockerfile or the files in docker/ of {}: fpkg server build rebuilds it",
                    image.tag,
                    plan.flux.display()
                ));
            }
            Some(_) => {}
        }
    }
    for (name, service) in plan.model.started(plan.settings.db.as_str()) {
        if service.build.is_some() {
            continue;
        }
        let Some(image) = &service.image else {
            continue;
        };
        if !docker::image_exists(ctx, image)? {
            ctx.out.status("Pulling", image);
            plan.compose(ctx, &["pull".to_string(), name.clone()], "auto", false)?;
        }
    }
    Ok(())
}

/// The files an image is built from that fpkg looks at: the Dockerfile, and the files
/// directly in the `docker` folder of the build context.
fn build_inputs(build: &docker::BuildModel) -> Vec<PathBuf> {
    let mut files = vec![build.context.join(&build.dockerfile)];
    if let Ok(rd) = std::fs::read_dir(build.context.join("docker")) {
        let mut found: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file())
            .collect();
        found.sort();
        files.extend(found);
    }
    files
}

/// The SHA-256 of the names and contents of `build_inputs`, which the image of a checkout
/// is labelled with, so that `up` sees when it was built from other versions of them.
pub fn inputs_hash(build: &docker::BuildModel) -> String {
    let mut bytes = Vec::new();
    for file in build_inputs(build) {
        let name = file.strip_prefix(&build.context).unwrap_or(&file);
        bytes.extend_from_slice(name.as_os_str().as_encoded_bytes());
        bytes.push(0);
        match std::fs::read(&file) {
            Ok(content) => {
                bytes.extend_from_slice(content.len().to_string().as_bytes());
                bytes.push(0);
                bytes.extend_from_slice(&content);
            }
            Err(_) => bytes.push(b'-'),
        }
        bytes.push(0);
    }
    fpkg_core::sha256_hex(&bytes)
}

/// `fpkg server up` and `fpkg server check` (which removes what it started afterwards).
/// Ctrl+C or SIGTERM ends the step under way, and the exit code is 130: before the
/// removal of what is left of the stack, the stack stays as it was; once that removal has
/// begun, it is finished and nothing is started; during the start or the wait, `up` leaves
/// the stack as it is and `check` removes it.
fn up(ctx: &Ctx, start: &ServerStart, check: bool) -> Result<()> {
    let plan = Plan::new(ctx, start, false)?;
    let name = &plan.settings.stack;
    let root = &plan.project.root;
    let explicit = start.stack.stack.is_some();
    claim(name, root, &plan.stack)?;
    signals::catch();
    signals::finishing(format!("stopping, and leaving the stack {name} as it was"));
    let prepared = prepare_images(ctx, &plan);
    if signals::interrupted() {
        return Err(untouched(ctx, name));
    }
    prepared?;
    let stack = Stack::of(ctx, name);
    if signals::interrupted() {
        return Err(untouched(ctx, name));
    }
    let stack = stack?;
    claim(name, root, &stack).map_err(|e| changed_meanwhile(name, e))?;
    create_mount_points(&plan.project)?;
    if signals::interrupted() {
        return Err(untouched(ctx, name));
    }
    if !stack.is_empty() {
        signals::finishing(format!(
            "finishing the removal of what was left of the stack {name}, and starting nothing"
        ));
        let (containers, networks, _) = remove(ctx, name, explicit, &stack, &[])?;
        if signals::interrupted() {
            signals::closing(&format!(
                "the signal came once the removal of what was left of the stack {name} was done"
            ));
            removed(ctx, name, containers, networks, None);
            ctx.out.note("Nothing was started.");
            return Err(exit_silent(EXIT_INTERRUPTED));
        }
    }
    signals::finishing(if check {
        format!("stopping docker compose up, then removing what it started of the stack {name}")
    } else {
        format!(
            "stopping docker compose up, and leaving what it started of the stack {name} ({} removes it)",
            down_command(name, explicit, false)
        )
    });
    ctx.out.status(
        "Starting",
        &format!(
            "{name} ({} on {}, {}, port {}) with flux from {}",
            plan.project.id,
            plan.settings.db.as_str(),
            plan.settings.env.as_str(),
            plan.port,
            plan.flux.display()
        ),
    );
    let composed = plan.compose(ctx, &up_args(plan.settings.db), "quiet", false);
    let started = Stack::of(ctx, name);
    signals::finishing(if check {
        format!("removing the stack {name}")
    } else {
        format!(
            "leaving the stack {name} as it is ({} removes it)",
            down_command(name, explicit, false)
        )
    });
    let result = match (composed, &started) {
        (Err(e), _) => Err(e),
        (Ok(()), _) if signals::interrupted() => Ok(EXIT_INTERRUPTED),
        (Ok(()), Err(e)) => Err(anyhow!("{e:#}")),
        (Ok(()), Ok(stack)) => {
            let extra = json!({ "project": plan.project.root, "port": plan.port });
            wait(ctx, name, stack, start.timeout, Some(extra))
        }
    };
    if check {
        signals::notice();
        clean_up(ctx, name, explicit, root, started.ok().as_ref())?;
    }
    signals::closing(AFTER_THE_LAST_STEP);
    if signals::interrupted() {
        return Err(exit_silent(EXIT_INTERRUPTED));
    }
    status(result?)
}

/// What the line says when a signal came after the last step of a command.
const AFTER_THE_LAST_STEP: &str =
    "the signal came after the last step, so nothing was left unfinished";

/// The end of `up` after Ctrl+C or SIGTERM before it changed the stack.
fn untouched(ctx: &Ctx, name: &str) -> anyhow::Error {
    signals::notice();
    ctx.out.note(&format!(
        "The stack {name} is as it was, and nothing was started."
    ));
    exit_silent(EXIT_INTERRUPTED)
}

/// `fpkg server down` for the stack `name`, with `--stack` when the user named it so, and
/// with `--volumes`.
fn down_command(name: &str, explicit: bool, volumes: bool) -> String {
    let mut c = "fpkg server down".to_string();
    if explicit {
        c.push_str(" --stack ");
        c.push_str(name);
    }
    if volumes {
        c.push_str(" --volumes");
    }
    c
}

/// The line that says what was removed of the stack `name`, and how many volumes when
/// `volumes` is given; nothing when nothing was.
fn removed(ctx: &Ctx, name: &str, containers: usize, networks: usize, volumes: Option<usize>) {
    if containers + networks + volumes.unwrap_or(0) == 0 {
        return;
    }
    let mut parts = vec![count(containers, "container"), count(networks, "network")];
    if let Some(v) = volumes {
        parts.push(count(v, "volume"));
    }
    ctx.out
        .status("Removed", &format!("{name} ({})", parts.join(", ")));
}

/// `claim`'s error for a stack that changed between the first look and the start.
fn changed_meanwhile(name: &str, e: anyhow::Error) -> anyhow::Error {
    match e.downcast::<Exit>() {
        Ok(x) => exit(
            x.code,
            format!(
                "the stack {name} changed while fpkg got ready to start it: {}",
                x.message.unwrap_or_default()
            ),
        ),
        Err(e) => e,
    }
}

/// What `check` does at the end: removes the containers and networks that the listing of
/// `started`, taken right after its `compose up`, holds, once Docker still says that they
/// are fpkg's for this project. Without that listing (it failed), it removes what the
/// current listing holds, after the same check. A listing that fails after Ctrl+C, which
/// reaches its docker call as well, is tried once more.
fn clean_up(
    ctx: &Ctx,
    name: &str,
    explicit: bool,
    root: &Path,
    started: Option<&Stack>,
) -> Result<()> {
    let left = match Stack::of(ctx, name) {
        Err(_) if signals::interrupted() => Stack::of(ctx, name),
        listed => listed,
    }
    .map_err(|e| unfinished(name, explicit, false, e))?;
    match left.owner() {
        Owner::Nobody => return Ok(()),
        Owner::Fpkg(r) if r == root => {}
        _ => {
            ctx.out.warn(&format!(
                "the stack {name} is no longer this project's, so check leaves it as it is"
            ));
            return Ok(());
        }
    }
    let ours = |all: &[Resource], before: Option<&[Resource]>| -> Vec<Resource> {
        all.iter()
            .filter(|r| before.is_none_or(|b| b.iter().any(|s| s.id == r.id)))
            .cloned()
            .collect()
    };
    let only = Stack {
        containers: ours(&left.containers, started.map(|s| s.containers.as_slice())),
        networks: ours(&left.networks, started.map(|s| s.networks.as_slice())),
        volumes: Vec::new(),
    };
    let (containers, networks, _) = remove(ctx, name, explicit, &only, &[])?;
    removed(ctx, name, containers, networks, None);
    Ok(())
}

/// Removes the containers of `stack`, its networks and the volumes `volumes`, and returns
/// how many of each it removed. It stops the servers first, then the databases they depend
/// on; Ctrl+C or SIGTERM ends that stop, the removal goes on with `rm -f`, and the volumes
/// stay. The docker calls run in a process group of their own, so that a Ctrl+C typed in
/// the terminal does not end them. Removing a container removes its anonymous volumes,
/// never a named one. A removal that fails names the command that finishes it, with
/// `--stack` when `explicit`.
fn remove(
    ctx: &Ctx,
    name: &str,
    explicit: bool,
    stack: &Stack,
    volumes: &[&Resource],
) -> Result<(usize, usize, usize)> {
    let fail = |e: anyhow::Error| unfinished(name, explicit, !volumes.is_empty(), e);
    let (servers, others): (Vec<&Resource>, Vec<&Resource>) = stack
        .containers
        .iter()
        .partition(|c| c.service() == Some(SERVICE));
    for group in [servers, others] {
        if signals::interrupted() {
            break;
        }
        let running: Vec<String> = group
            .iter()
            .filter(|c| c.container.as_ref().is_some_and(|s| s.running))
            .map(|c| c.id.clone())
            .collect();
        if running.is_empty() {
            continue;
        }
        let mut args = vec!["stop".to_string()];
        args.extend(running);
        match docker::run_unless_interrupted(ctx, &args, REMOVAL).map_err(fail)? {
            None => break,
            Some(out) if !out.status.success() && !signals::interrupted() => {
                return Err(fail(docker::failed(&docker::what(&args), &out)));
            }
            Some(_) => {}
        }
    }
    signals::notice();
    if !stack.containers.is_empty() {
        let mut args = vec!["rm".to_string(), "-f".into(), "-v".into()];
        args.extend(stack.containers.iter().map(|c| c.id.clone()));
        run_quietly(ctx, &args).map_err(fail)?;
    }
    if !stack.networks.is_empty() {
        let mut args = vec!["network".to_string(), "rm".into()];
        args.extend(stack.networks.iter().map(|n| n.id.clone()));
        run_quietly(ctx, &args).map_err(fail)?;
    }
    if volumes.is_empty() {
        return Ok((stack.containers.len(), stack.networks.len(), 0));
    }
    if signals::interrupted() {
        signals::notice();
        return Ok((stack.containers.len(), stack.networks.len(), 0));
    }
    signals::finishing(format!(
        "finishing the deletion of the volumes of the stack {name}"
    ));
    let mut args = vec!["volume".to_string(), "rm".into()];
    args.extend(volumes.iter().map(|v| v.id.clone()));
    run_quietly(ctx, &args).map_err(fail)?;
    Ok((stack.containers.len(), stack.networks.len(), volumes.len()))
}

/// The error of a removal of the stack `name` that did not finish, with the command that
/// finishes it (with `--stack` when `explicit`), and exit 130 when Ctrl+C or SIGTERM has
/// come.
fn unfinished(name: &str, explicit: bool, volumes: bool, e: anyhow::Error) -> anyhow::Error {
    let text = format!("{e:#}");
    let meanwhile = if text.to_ascii_lowercase().contains("no such") {
        format!(" Something else removed part of the stack {name} meanwhile.")
    } else {
        String::new()
    };
    let command = down_command(name, explicit, volumes);
    let finish = if volumes {
        format!("{command} finishes the removal, and what its volumes hold is lost")
    } else {
        format!("{command} finishes the removal")
    };
    let code = if signals::interrupted() {
        EXIT_INTERRUPTED
    } else {
        EXIT_FAILURE
    };
    exit(code, format!("{text}.{meanwhile} {finish}"))
}

/// Runs `docker` with `args`, keeping its standard output (the ids it names) to itself.
fn run_quietly(ctx: &Ctx, args: &[String]) -> Result<()> {
    let out = docker::run(ctx, args, REMOVAL)?;
    if !out.status.success() {
        return Err(docker::failed(&docker::what(args), &out));
    }
    Ok(())
}

/// `fpkg server config`: the configuration Compose resolves for the stack, on standard
/// output.
fn config(ctx: &Ctx, start: &ServerStart) -> Result<()> {
    let plan = Plan::new(ctx, start, true)?;
    let mut args = Vec::new();
    if plan.settings.db != Database::Sqlite {
        args.push("--profile".to_string());
        args.push(plan.settings.db.as_str().to_string());
    }
    args.push("config".into());
    plan.compose(ctx, &args, "quiet", true)
}

/// `%g` of a number of seconds, as the report has always written it.
fn seconds(s: f64) -> String {
    if s.fract() == 0.0 && s.abs() < 1e15 {
        format!("{}", s as i64)
    } else {
        format!("{s}")
    }
}

/// `docker` with its standard output and standard error in one pipe, as a terminal would
/// show them.
fn spawn_merged(
    mut command: std::process::Command,
) -> Result<(std::process::Child, std::io::PipeReader)> {
    let (reader, writer) = std::io::pipe()?;
    command
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let child = command.spawn().map_err(docker::spawn_error)?;
    drop(command);
    Ok((child, reader))
}

/// Follows the log of the server since it started until Flux has booted and been quiet
/// for a while, until `timeout`, or until Ctrl+C or SIGTERM during `up` or `check`, then
/// prints how the boot went and the report, with `extra` in the JSON. Returns 1 when it
/// did not boot or the log has errors or warnings.
fn wait(ctx: &Ctx, name: &str, stack: &Stack, timeout: f64, extra: Option<Value>) -> Result<u8> {
    let server = server_of(name, stack)?;
    let started = started_at(server);
    let args: Vec<String> = ["logs", "-f", "--since", &started, &server.id]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (mut child, mut reader) = spawn_merged(docker::command(ctx, &args))?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut chunk = vec![0u8; 65536];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if tx.send(chunk[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    let mut data: Vec<u8> = Vec::new();
    let mut booted_at: Option<Instant> = None;
    let mut last_output = Instant::now();
    let mut stream_open = true;
    let needle = report::BOOT_LINE.as_bytes();
    while Instant::now() < deadline && !signals::interrupted() {
        if booted_at.is_some() && last_output.elapsed() >= SETTLE {
            break;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(Duration::from_millis(200))) {
            Ok(chunk) => {
                let from = data.len().saturating_sub(needle.len());
                data.extend_from_slice(&chunk);
                last_output = Instant::now();
                if booted_at.is_none() && data[from..].windows(needle.len()).any(|w| w == needle) {
                    booted_at = Some(last_output);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                stream_open = false;
                break;
            }
        }
    }
    signals::notice();
    let _ = child.kill();
    let _ = child.wait();
    while let Ok(chunk) = rx.try_recv() {
        data.extend_from_slice(&chunk);
    }
    let text = String::from_utf8_lossy(&data);
    let boot = Boot::of(&text, || {
        if signals::interrupted() {
            "interrupted".to_string()
        } else if !stream_open || !running(ctx, &server.id) {
            "the server stopped".to_string()
        } else {
            format!("timed out after {}s", seconds(timeout))
        }
    });
    let report = Report::of(&text);
    if ctx.out.json {
        let mut v = json!({ "stack": name, "boot": boot.json(), "report": report.json() });
        if let (Some(map), Some(Value::Object(more))) = (v.as_object_mut(), extra) {
            map.extend(more);
        }
        ctx.emit_json(v);
    } else {
        print!("{}{}", boot.render(), report.render());
    }
    Ok(u8::from(!boot.booted() || !report.is_clean()))
}

/// The log of the server since it started.
fn read_log(ctx: &Ctx, server: &Resource) -> Result<String> {
    let started = started_at(server);
    let args: Vec<String> = ["logs", "--since", &started, &server.id]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (mut child, mut reader) = spawn_merged(docker::command(ctx, &args))?;
    let mut data = Vec::new();
    reader.read_to_end(&mut data)?;
    child.wait()?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}

/// `fpkg server errors`.
fn errors(ctx: &Ctx, name: &str, stack: &Stack) -> Result<()> {
    let server = server_of(name, stack)?;
    let report = Report::of(&read_log(ctx, server)?);
    if ctx.out.json {
        ctx.emit_json(json!({ "stack": name, "report": report.json() }));
    } else {
        print!("{}", report.render());
    }
    status(u8::from(!report.is_clean()))
}

/// A line of the log as `fpkg server logs` prints it: without escape sequences and
/// carriage returns.
pub fn log_line(line: &[u8]) -> String {
    report::plain(&String::from_utf8_lossy(line)).replace('\r', "")
}

/// `fpkg server logs`: the log since the server started, line by line, as `log_line`
/// prints each.
fn logs(ctx: &Ctx, name: &str, stack: &Stack, follow: bool, extra: &[String]) -> Result<()> {
    let server = server_of(name, stack)?;
    let mut args = vec!["logs".to_string(), "--since".into(), started_at(server)];
    if follow {
        args.push("-f".into());
    }
    args.extend(extra.iter().cloned());
    args.push(server.id.clone());
    let (mut child, mut reader) = spawn_merged(docker::command(ctx, &args))?;
    let stdout = std::io::stdout();
    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; 65536];
    let write_line = |line: &[u8], out: &mut std::io::StdoutLock| -> std::io::Result<()> {
        writeln!(out, "{}", log_line(line))
    };
    loop {
        let n = reader.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        pending.extend_from_slice(&chunk[..n]);
        let mut out = stdout.lock();
        while let Some(at) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=at).collect();
            if write_line(&line[..line.len() - 1], &mut out).is_err() {
                let _ = child.kill();
                let _ = child.wait();
                return Ok(());
            }
        }
        let _ = out.flush();
    }
    if !pending.is_empty() {
        let _ = write_line(&pending, &mut stdout.lock());
    }
    let code = child.wait()?;
    match code.code() {
        Some(0) => Ok(()),
        Some(c) => Err(exit_silent(u8::try_from(c).unwrap_or(EXIT_FAILURE))),
        None => Err(exit_silent(EXIT_FAILURE)),
    }
}

/// The Unix socket of the Docker daemon, from the current context.
fn docker_socket(ctx: &Ctx) -> Result<String> {
    let host = docker::output(
        ctx,
        &[
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
        ],
        METADATA,
    )?;
    let host = host.trim();
    match host.strip_prefix("unix://") {
        Some(path) => Ok(path.to_string()),
        None => Err(exit(
            EXIT_HUMAN,
            format!(
                "fpkg server console needs a Docker daemon on a Unix socket, and the endpoint is \"{host}\""
            ),
        )),
    }
}

/// The console command of the words after the options, or why it cannot be typed: it
/// has to be one line without control characters, since `^C` would stop the server and
/// `^P^Q` would detach from it.
pub fn console_command(words: &[String]) -> Result<String> {
    let command = words.join(" ");
    let command = command.trim();
    if command.is_empty() {
        return Err(exit(
            EXIT_HUMAN,
            "fpkg server console takes a console command",
        ));
    }
    if command.chars().any(char::is_control) {
        return Err(exit(
            EXIT_HUMAN,
            "a console command is one line without control characters",
        ));
    }
    Ok(command.to_string())
}

/// `fpkg server console`.
fn console(ctx: &Ctx, t: &Target, idle: f64, words: &[String]) -> Result<()> {
    let command = console_command(words)?;
    let stack = Stack::of(ctx, &t.name)?;
    match stack.owner() {
        Owner::Other => return Err(not_ours(&t.name, &stack)),
        Owner::Fpkg(root) => guard_checkout(t, &root, "console", "type into it")?,
        Owner::Nobody => {}
    }
    let server = server_of(&t.name, &stack)?;
    if !server.container.as_ref().is_some_and(|c| c.running) {
        return Err(exit(
            EXIT_FAILURE,
            format!("the server of the stack {} is not running", t.name),
        ));
    }
    let marker = console::marker();
    let (output, outcome, echoed) = type_into(ctx, &server.id, &command, &marker, idle)?;
    let answer = console::answer(&output, &command, &marker, echoed).join("\n");
    if ctx.out.json {
        ctx.emit_json(json!({
            "stack": t.name,
            "command": command,
            "answer": answer,
            "complete": outcome == console::Outcome::Answered,
        }));
    } else {
        println!("{answer}");
    }
    match outcome {
        console::Outcome::Answered => Ok(()),
        console::Outcome::Closed => Err(exit(
            EXIT_FAILURE,
            format!(
                "the console of the stack {} closed before it answered: has the server stopped? (fpkg server logs shows its last lines)",
                t.name
            ),
        )),
        console::Outcome::TimedOut => Err(exit(
            EXIT_FAILURE,
            format!(
                "no answer from the console within {}s",
                console::ANSWER_WITHIN.as_secs()
            ),
        )),
    }
}

/// Types `command` into the console of `container`, then the echo of `marker`, and
/// returns what the console printed, how reading it ended and whether the console echoes
/// what is typed (it is a terminal).
#[cfg(unix)]
fn type_into(
    ctx: &Ctx,
    container: &str,
    command: &str,
    marker: &str,
    idle: f64,
) -> Result<(String, console::Outcome, bool)> {
    let socket = docker_socket(ctx)?;
    let failed = |e: anyhow::Error| exit(EXIT_FAILURE, format!("{e:#}"));
    let mut console = console::Console::attach(&socket, container).map_err(failed)?;
    let reading = console::Reading::new(
        Instant::now(),
        console::ANSWER_WITHIN,
        Duration::from_secs_f64(idle),
    );
    let outcome = console
        .run(&console::input(command, marker), marker, reading)
        .map_err(failed)?;
    Ok((
        String::from_utf8_lossy(&console.output).into_owned(),
        outcome,
        !console.multiplexed,
    ))
}

#[cfg(not(unix))]
fn type_into(
    _: &Ctx,
    _: &str,
    _: &str,
    _: &str,
    _: f64,
) -> Result<(String, console::Outcome, bool)> {
    Err(exit(
        EXIT_HUMAN,
        "fpkg server console needs a Docker daemon on a Unix socket, which this system does not have",
    ))
}

/// `fpkg server down [--volumes]`.
fn down(ctx: &Ctx, t: &Target, volumes: bool) -> Result<()> {
    let name = &t.name;
    if !t.explicit && std::env::var_os("FLUX_SERVER_PROJECT").is_some() {
        return Err(exit(
            EXIT_HUMAN,
            format!(
                "FLUX_SERVER_PROJECT is set, which fpkg server does not read, so down would remove {name} instead of the stack it names: name the stack with --stack"
            ),
        ));
    }
    let stack = Stack::of(ctx, name)?;
    let owner = stack.owner();
    if owner == Owner::Other {
        return Err(not_ours(name, &stack));
    }
    let here = t.project.as_ref().map(|p| p.root.as_path());
    let ours = stack.fpkg_volumes();
    let foreign = stack.foreign_volumes();
    let doomed: Vec<&Resource> = if volumes {
        let elsewhere: Vec<&Resource> = ours
            .iter()
            .filter(|v| v.project().as_deref() != here)
            .copied()
            .collect();
        if let Some(root) = elsewhere.iter().find_map(|v| v.project()) {
            let theirs: Vec<&Resource> = elsewhere
                .iter()
                .filter(|v| v.project().as_ref() == Some(&root))
                .copied()
                .collect();
            let listed = names(&theirs);
            return Err(exit(
                EXIT_HUMAN,
                format!(
                    "the volumes of the stack {name} ({listed}) were created for {r}, {}, and fpkg server removes volumes only in the checkout they were created for: run fpkg server down --volumes --stack {name} in {r}; if that checkout is gone, docker volume rm {listed} removes them, and what they hold is lost",
                    place(here),
                    r = root.display(),
                ),
            ));
        }
        if owner == Owner::Nobody && ours.is_empty() && !foreign.is_empty() {
            let foreign = names(&foreign);
            return Err(exit(
                EXIT_HUMAN,
                format!(
                    "fpkg server did not create the volumes of the stack {name} ({foreign}), so it leaves them: docker volume rm {foreign} removes them, and what they hold is lost"
                ),
            ));
        }
        ours
    } else {
        Vec::new()
    };
    if let Owner::Fpkg(root) = &owner {
        guard_checkout(t, root, "down", "remove its containers and network")?;
    }
    signals::catch();
    signals::finishing(if doomed.is_empty() {
        format!("finishing the removal of the stack {name}")
    } else {
        format!("removing the containers and network of the stack {name}, and leaving its volumes")
    });
    let only = Stack {
        containers: stack.containers.clone(),
        networks: stack.networks.clone(),
        volumes: Vec::new(),
    };
    let (containers, networks, deleted) = remove(ctx, name, t.explicit, &only, &doomed)?;
    if containers + networks + deleted == 0 && doomed.is_empty() {
        ctx.out
            .note(&format!("the stack {name} has nothing to remove"));
    } else {
        removed(ctx, name, containers, networks, volumes.then_some(deleted));
    }
    if deleted < doomed.len() {
        let left = names(&doomed);
        ctx.out.warn(&format!(
            "left the volumes of the stack {name} after the signal: {left}; {} deletes them, and what they hold is lost",
            down_command(name, t.explicit, true)
        ));
    }
    if volumes && !foreign.is_empty() {
        let foreign = names(&foreign);
        ctx.out.warn(&format!(
            "left the volumes fpkg server did not create: {foreign} (docker volume rm {foreign} removes them, and what they hold is lost)"
        ));
    }
    signals::closing(AFTER_THE_LAST_STEP);
    if signals::interrupted() {
        return Err(exit_silent(EXIT_INTERRUPTED));
    }
    Ok(())
}

/// `n thing` or `n things`.
fn count(n: usize, thing: &str) -> String {
    if n == 1 {
        format!("1 {thing}")
    } else {
        format!("{n} {thing}s")
    }
}

/// `fpkg server build [--flux <dir>] [args...]`: `docker compose build` of the image of the
/// checkout, under the tag of the checkout.
fn build(ctx: &Ctx, flag: Option<&Path>, extra: &[String]) -> Result<()> {
    let project = match ctx.project() {
        Ok(p) => Some(p),
        Err(e) if flag.is_some() && ctx.project_flag.is_none() && no_project(&e) => None,
        Err(e) => return Err(e),
    };
    let flux = flux_checkout(project.as_ref(), flag)?;
    let env: Vec<(&str, Option<String>)> = match project.as_ref().filter(|p| p.gamemode) {
        Some(p) => {
            let root = p.root.to_string_lossy().into_owned();
            COMPOSE_VARIABLES
                .iter()
                .map(|v| {
                    let value = match *v {
                        "FLUX_PROJECT" => Some(p.id.clone()),
                        "FLUX_PROJECT_PATH" => Some(root.clone()),
                        _ => None,
                    };
                    (*v, value)
                })
                .collect()
        }
        None => COMPOSE_VARIABLES.iter().map(|v| (*v, None)).collect(),
    };
    let compose = Compose {
        stack: BUILD_STACK,
        flux: &flux,
        env: &env,
    };
    let model = compose.model(ctx)?;
    let Some(image) = Image::of(&model, &flux) else {
        return Err(exit(
            EXIT_HUMAN,
            format!(
                "the service {SERVICE} of {} has no build section, so there is no image to build",
                flux.display()
            ),
        ));
    };
    let mut args = vec!["build".to_string()];
    args.extend(extra.iter().cloned());
    ctx.out.status(
        "Building",
        &format!("{} from {}", image.tag, flux.display()),
    );
    compose.run(ctx, &build_override(&image, &flux), &args, "auto", false)
}

/// `fpkg server list`: the stacks whose server container has fpkg's label.
fn list(ctx: &Ctx) -> Result<()> {
    let ids = docker::output(
        ctx,
        &[
            "ps",
            "-a",
            "-q",
            "--no-trunc",
            "--filter",
            &format!("label={LABEL_DB}"),
        ],
        METADATA,
    )?;
    let ids: Vec<String> = ids.split_whitespace().map(str::to_string).collect();
    let mut servers = docker::inspect_present(ctx, Kind::Container, &ids)?;
    servers.retain(|r| r.service() == Some(SERVICE));
    servers.sort_by(|a, b| {
        a.labels
            .get(COMPOSE_PROJECT)
            .cmp(&b.labels.get(COMPOSE_PROJECT))
    });
    let label = |r: &Resource, key: &str| r.labels.get(key).cloned().unwrap_or_default();
    if ctx.out.json {
        let rows: Vec<Value> = servers
            .iter()
            .map(|r| {
                let state = r.container.clone().unwrap_or_default();
                json!({
                    "stack": label(r, COMPOSE_PROJECT),
                    "state": state.status,
                    "port": state.port,
                    "db": label(r, LABEL_DB),
                    "project": label(r, LABEL_PROJECT),
                    "flux": label(r, LABEL_FLUX),
                })
            })
            .collect();
        ctx.emit_json(json!(rows));
        return Ok(());
    }
    if servers.is_empty() {
        ctx.out
            .note("no stacks started by fpkg server (fpkg server up starts one)");
        return Ok(());
    }
    let mut rows = vec![vec![
        "STACK".to_string(),
        "STATE".into(),
        "PORT".into(),
        "DB".into(),
        "PROJECT".into(),
    ]];
    for r in &servers {
        let state = r.container.clone().unwrap_or_default();
        rows.push(vec![
            label(r, COMPOSE_PROJECT),
            state.status,
            state.port.unwrap_or_else(|| "-".into()),
            label(r, LABEL_DB),
            label(r, LABEL_PROJECT),
        ]);
    }
    print!("{}", table(&rows));
    Ok(())
}
