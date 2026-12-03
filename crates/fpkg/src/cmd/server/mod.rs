//! `fpkg server`: the development server of a gamemode project, a Garry's Mod server in
//! Docker run by the `docker-compose.yml` of the project's flux checkout, with the
//! project and its packages mounted from where they resolve on the host.
//!
//! Each stack is a Docker Compose project of its own (`--stack`), so that several run side
//! by side. fpkg labels the server container and the network of a stack it starts with
//! the project directory, and never stops, replaces or types into a stack without that
//! label: a stack started by hand stays as it is.

mod console;
mod report;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use fpkg_core::config::Config;
use fpkg_core::project::{self, Marker, PACKAGES_DIR, Project, ProjectError};
use fpkg_core::spec::Env;
use serde_json::{Value, json};

use super::{Ctx, exit, exit_silent};
use crate::output::table;
use crate::{EXIT_FAILURE, EXIT_HUMAN, ServerCmd, ServerStack, ServerStart};

use report::{Boot, Report};

/// The compose file of a flux checkout, and the override Compose merges in after it.
const COMPOSE_FILE: &str = "docker-compose.yml";
const COMPOSE_OVERRIDE: &str = "docker-compose.override.yml";
/// The service of the server in the compose file.
const SERVICE: &str = "flux";
/// The databases, the first being the default. The others are profiles of the compose file.
pub const DATABASES: [&str; 3] = ["sqlite", "postgres", "mariadb"];
/// The port on the host unless one is set, so that a stack does not take 27015, where a
/// server started by hand is.
pub const DEFAULT_PORT: u16 = 27115;
/// Where the gamemodes are in the container.
const GAMEMODES: &str = "/home/steam/flux_server/garrysmod/gamemodes";
/// How long Flux has to be quiet after the boot line before the boot counts as done.
const SETTLE: Duration = Duration::from_secs(5);

/// The labels fpkg puts on the server container (all three) and the network (the first)
/// of a stack it starts.
pub const LABEL_PROJECT: &str = "dev.fluxpkg.project";
pub const LABEL_FLUX: &str = "dev.fluxpkg.flux";
pub const LABEL_DB: &str = "dev.fluxpkg.db";
/// The labels of Docker Compose that name the project and the service of a resource.
const COMPOSE_PROJECT: &str = "com.docker.compose.project";
const COMPOSE_SERVICE: &str = "com.docker.compose.service";

/// The variables of the compose file that fpkg sets from the project and its settings.
/// One that a setting leaves unset is taken out of the environment of Compose, so that
/// only the `.env` file of the flux checkout and the defaults of the compose file apply.
/// The gamemode and the directory of the project are given under the names of both
/// versions of the compose file: `FLUX_PROJECT` and `FLUX_PROJECT_PATH`, and the
/// `FLUX_SCHEMA` and `FLUX_SCHEMA_PATH` of a checkout of flux-ce that still reads those.
pub const COMPOSE_VARIABLES: [&str; 8] = [
    "FLUX_PROJECT",
    "FLUX_PROJECT_PATH",
    "FLUX_SCHEMA",
    "FLUX_SCHEMA_PATH",
    "FLUX_PORT",
    "FLUX_ENV",
    "FLUX_MAP",
    "FLUX_WORKSHOP_COLLECTION",
];

pub fn run(ctx: &Ctx, action: ServerCmd) -> Result<()> {
    match action {
        ServerCmd::Up { start } => up(ctx, &start, false),
        ServerCmd::Check { start } => up(ctx, &start, true),
        ServerCmd::Wait { stack, timeout } => {
            let stack = locate(ctx, &stack)?;
            status(wait(ctx, &stack, timeout)?)
        }
        ServerCmd::Errors { stack } => errors(ctx, &locate(ctx, &stack)?),
        ServerCmd::Logs {
            stack,
            follow,
            args,
        } => logs(ctx, &locate(ctx, &stack)?, follow, &args),
        ServerCmd::Console {
            stack,
            idle,
            command,
        } => console(ctx, &locate(ctx, &stack)?, idle, &command),
        ServerCmd::Down { stack, volumes } => down(ctx, &locate(ctx, &stack)?, volumes),
        ServerCmd::Build { flux, args } => build(ctx, flux.as_deref(), &args),
        ServerCmd::List => list(ctx),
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

/// What the settings of a stack are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub stack: String,
    pub port: u16,
    pub map: Option<String>,
    pub workshop_collection: Option<String>,
    pub db: String,
    pub env: Env,
}

impl Settings {
    /// The settings from the flags, else the configuration, else the defaults.
    pub fn resolve(
        start: &ServerStart,
        env_flag: Option<Env>,
        config: &Config,
        project_id: &str,
    ) -> Result<Settings> {
        let server = &config.server;
        let stack = stack_name(start.stack.stack.as_deref(), config, Some(project_id))?;
        let port = start.port.or(server.port).unwrap_or(DEFAULT_PORT);
        if port == 0 {
            return Err(exit(EXIT_HUMAN, "the port of the server cannot be 0"));
        }
        let db = start
            .db
            .clone()
            .or_else(|| server.db.clone())
            .unwrap_or_else(|| DATABASES[0].to_string());
        if !DATABASES.contains(&db.as_str()) {
            return Err(exit(
                EXIT_HUMAN,
                format!(
                    "[server] db is '{db}'; the database is one of {}",
                    DATABASES.join(", ")
                ),
            ));
        }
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

/// The stack: `--stack`, else `[server] stack`, else `fpkg-<project id>`.
pub fn stack_name(flag: Option<&str>, config: &Config, project_id: Option<&str>) -> Result<String> {
    let name = match (flag, &config.server.stack, project_id) {
        (Some(name), _, _) => name.to_string(),
        (None, Some(name), _) => name.clone(),
        (None, None, Some(id)) => default_stack(id),
        (None, None, None) => {
            return Err(exit(
                EXIT_HUMAN,
                "no project here to name the stack after: run it in the project, pass --project <dir>, or name the stack with --stack",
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

/// `fpkg-<id>`, with what a Compose project name cannot have replaced.
pub fn default_stack(id: &str) -> String {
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
    format!("fpkg-{id}")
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

/// The stack a command that reads or stops it works on. A stack that is named needs no
/// project.
fn locate(ctx: &Ctx, flag: &ServerStack) -> Result<String> {
    let project = match ctx.project() {
        Ok(p) => Some(p),
        Err(e)
            if ctx.project_flag.is_none()
                && e.downcast_ref::<ProjectError>()
                    .is_some_and(|pe| matches!(pe, ProjectError::NotFound(_))) =>
        {
            None
        }
        Err(e) => return Err(e),
    };
    let config = ctx.config(project.as_ref())?;
    stack_name(
        flag.stack.as_deref(),
        &config,
        project.as_ref().map(|p| p.id.as_str()),
    )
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

/// The override that fpkg gives Compose after the compose files of the checkout: the
/// labels of the stack, the SQLite database in a volume of the stack instead of the
/// `docker/sqlite` folder of the checkout, and every package of `mounts` at its place.
pub fn override_file(gamemode: &str, mounts: &[Mount], labels: &[(&str, String)]) -> String {
    let mut s = String::from("services:\n  flux:\n");
    if !labels.is_empty() {
        s.push_str("    labels:\n");
        for (key, value) in labels {
            s.push_str(&format!("      {key}: {}\n", quoted(value)));
        }
    }
    s.push_str("    volumes:\n      - sqlite:/home/steam/sqlite\n");
    for m in mounts {
        s.push_str(&format!(
            "      - type: bind\n        source: {}\n        target: {}\n",
            quoted(&m.source.to_string_lossy()),
            quoted(&format!("{GAMEMODES}/{gamemode}/{PACKAGES_DIR}/{}", m.id))
        ));
    }
    if let Some((key, value)) = labels.iter().find(|(k, _)| *k == LABEL_PROJECT) {
        s.push_str(&format!(
            "networks:\n  default:\n    labels:\n      {key}: {}\n",
            quoted(value)
        ));
    }
    s.push_str("volumes:\n  sqlite:\n");
    s
}

/// The variables of the compose file for the project at `root` with the gamemode `id`:
/// each with its value, or `None` to take it out of the environment.
pub fn compose_env(id: &str, root: &Path, s: &Settings) -> Vec<(&'static str, Option<String>)> {
    let root = root.to_string_lossy().into_owned();
    vec![
        ("FLUX_PROJECT", Some(id.to_string())),
        ("FLUX_PROJECT_PATH", Some(root.clone())),
        ("FLUX_SCHEMA", Some(id.to_string())),
        ("FLUX_SCHEMA_PATH", Some(root)),
        ("FLUX_PORT", Some(s.port.to_string())),
        ("FLUX_ENV", Some(s.env.as_str().to_string())),
        ("FLUX_MAP", s.map.clone()),
        ("FLUX_WORKSHOP_COLLECTION", s.workshop_collection.clone()),
    ]
}

/// The arguments of `docker compose` before its command, with the compose files of the
/// checkout `flux` and the override on standard input.
pub fn compose_args(stack: &str, flux: &Path, progress: &str) -> Vec<String> {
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
    args.push("-f".into());
    args.push("-".into());
    args
}

/// The arguments of `docker compose up` that start the stack on `db`.
pub fn up_args(db: &str) -> Vec<String> {
    let mut args = Vec::new();
    if db != DATABASES[0] {
        args.push("--profile".to_string());
        args.push(db.to_string());
    }
    args.push("up".into());
    args.push("-d".into());
    args
}

/// `docker` with `args`, printed under `-v`.
fn docker(ctx: &Ctx, args: &[String]) -> Command {
    ctx.out.verbose(&format!("docker {}", args.join(" ")));
    let mut c = Command::new("docker");
    c.args(args);
    c
}

/// Why `docker` could not be run.
fn spawn_error(e: std::io::Error) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        exit(
            EXIT_FAILURE,
            "docker is not installed, or not in PATH: the development server runs in Docker",
        )
    } else {
        anyhow!("running docker: {e}")
    }
}

/// Runs `docker` with `args` and returns its standard output; a failure is an error with
/// what it wrote to standard error.
fn docker_output(ctx: &Ctx, args: &[&str]) -> Result<String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let out = docker(ctx, &args)
        .stdin(Stdio::null())
        .output()
        .map_err(spawn_error)?;
    if !out.status.success() {
        return Err(anyhow!(
            "docker {} failed: {}",
            args.first().map(String::as_str).unwrap_or_default(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `docker` with its standard output and standard error in one pipe, as a terminal would
/// show them.
fn spawn_merged(mut command: Command) -> Result<(Child, std::io::PipeReader)> {
    let (reader, writer) = std::io::pipe()?;
    command
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(writer);
    let child = command.spawn().map_err(spawn_error)?;
    drop(command);
    Ok((child, reader))
}

/// A container or a network of a stack, as `docker inspect` describes it.
#[derive(Clone, Debug, Default)]
pub struct Resource {
    pub id: String,
    pub labels: BTreeMap<String, String>,
    /// For a container: whether it runs, when it started, its state and the host port of
    /// the server.
    pub container: Option<ContainerState>,
}

#[derive(Clone, Debug, Default)]
pub struct ContainerState {
    pub running: bool,
    pub started_at: String,
    pub status: String,
    pub port: Option<String>,
}

impl Resource {
    /// One entry of the array `docker inspect` prints, a container or a network.
    pub fn from_inspect(v: &Value) -> Resource {
        let labels_of = |v: &Value| -> BTreeMap<String, String> {
            v.as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default()
        };
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        let state = &v["State"];
        let container = state.is_object().then(|| ContainerState {
            running: state["Running"].as_bool().unwrap_or(false),
            started_at: text(&state["StartedAt"]),
            status: text(&state["Status"]),
            port: v["HostConfig"]["PortBindings"]
                .as_object()
                .and_then(|m| m.values().find_map(|b| b[0]["HostPort"].as_str()))
                .map(str::to_string),
        });
        let labels = if container.is_some() {
            labels_of(&v["Config"]["Labels"])
        } else {
            labels_of(&v["Labels"])
        };
        Resource {
            id: text(&v["Id"]),
            labels,
            container,
        }
    }

    fn service(&self) -> Option<&str> {
        self.labels.get(COMPOSE_SERVICE).map(String::as_str)
    }
}

/// Who started a stack.
#[derive(Debug, PartialEq, Eq)]
pub enum Owner {
    /// Nothing of it exists but volumes.
    Nobody,
    /// fpkg, for the project at this directory.
    Fpkg(PathBuf),
    /// Someone else: none of its containers and networks has fpkg's label.
    Other,
}

/// The containers and networks of a stack.
#[derive(Debug, Default)]
pub struct Stack {
    pub containers: Vec<Resource>,
    pub networks: Vec<Resource>,
}

impl Stack {
    fn of(ctx: &Ctx, name: &str) -> Result<Stack> {
        let filter = format!("label={COMPOSE_PROJECT}={name}");
        let containers =
            docker_output(ctx, &["ps", "-a", "-q", "--no-trunc", "--filter", &filter])?;
        let networks = docker_output(
            ctx,
            &["network", "ls", "-q", "--no-trunc", "--filter", &filter],
        )?;
        let containers: Vec<&str> = containers.split_whitespace().collect();
        let networks: Vec<&str> = networks.split_whitespace().collect();
        Ok(Stack {
            containers: inspect(ctx, "container", &containers)?,
            networks: inspect(ctx, "network", &networks)?,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.containers.is_empty() && self.networks.is_empty()
    }

    pub fn owner(&self) -> Owner {
        if self.is_empty() {
            return Owner::Nobody;
        }
        self.containers
            .iter()
            .chain(&self.networks)
            .find_map(|r| r.labels.get(LABEL_PROJECT))
            .map_or(Owner::Other, |p| Owner::Fpkg(PathBuf::from(p)))
    }

    /// The server container.
    pub fn server(&self) -> Option<&Resource> {
        self.containers
            .iter()
            .find(|c| c.service() == Some(SERVICE))
    }
}

/// `docker inspect` of the resources of a type with the ids `ids`; one that is gone in the
/// meantime is left out.
fn inspect(ctx: &Ctx, kind: &str, ids: &[&str]) -> Result<Vec<Resource>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut args: Vec<String> = vec!["inspect".into(), "--type".into(), kind.into()];
    args.extend(ids.iter().map(|s| s.to_string()));
    let out = docker(ctx, &args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(spawn_error)?;
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Array(Vec::new()));
    Ok(parsed
        .as_array()
        .map(|a| a.iter().map(Resource::from_inspect).collect())
        .unwrap_or_default())
}

/// The error for a stack that fpkg did not start.
fn not_ours(stack: &str) -> anyhow::Error {
    exit(
        EXIT_HUMAN,
        format!(
            "the stack {stack} was not started by fpkg server, which leaves it as it is: choose another --stack, or remove it yourself with docker compose -p {stack} down"
        ),
    )
}

/// The server container of the stack, which has to exist.
fn server_container(ctx: &Ctx, stack: &str) -> Result<(Stack, Resource)> {
    let s = Stack::of(ctx, stack)?;
    match s.server().cloned() {
        Some(c) => Ok((s, c)),
        None => Err(exit(
            EXIT_FAILURE,
            format!("the stack {stack} is not up (fpkg server up starts it)"),
        )),
    }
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
    inspect(ctx, "container", &[id])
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

/// `fpkg server up` and `fpkg server check` (which removes the stack again afterwards).
fn up(ctx: &Ctx, start: &ServerStart, check: bool) -> Result<()> {
    let project = gamemode_project(ctx)?;
    let config = ctx.config(Some(&project))?;
    let settings = Settings::resolve(start, ctx.env_flag, &config, &project.id)?;
    let flux = flux_checkout(Some(&project), start.flux.as_deref())?;
    let mounts = package_mounts(&project)?;
    let stack = Stack::of(ctx, &settings.stack)?;
    match stack.owner() {
        Owner::Other => return Err(not_ours(&settings.stack)),
        Owner::Fpkg(other) if other != project.root => {
            return Err(exit(
                EXIT_HUMAN,
                format!(
                    "the stack {} runs {}: fpkg --project {} server down --stack {} removes it, or choose another --stack",
                    settings.stack,
                    other.display(),
                    other.display(),
                    settings.stack
                ),
            ));
        }
        _ => {}
    }
    create_mount_points(&project)?;
    if !stack.is_empty() {
        remove(ctx, &settings.stack, &stack, false)?;
    }
    let labels = [
        (LABEL_PROJECT, project.root.to_string_lossy().into_owned()),
        (LABEL_FLUX, flux.to_string_lossy().into_owned()),
        (LABEL_DB, settings.db.clone()),
    ];
    let overlay = override_file(&project.id, &mounts, &labels);
    ctx.out.status(
        "Starting",
        &format!(
            "{} ({} on {}, {}, port {}) with flux from {}",
            settings.stack,
            project.id,
            settings.db,
            settings.env.as_str(),
            settings.port,
            flux.display()
        ),
    );
    let started = compose(
        ctx,
        &settings.stack,
        &flux,
        &overlay,
        &compose_env(&project.id, &project.root, &settings),
        &up_args(&settings.db),
        "quiet",
    )
    .and_then(|()| wait(ctx, &settings.stack, start.timeout));
    if check {
        let left = Stack::of(ctx, &settings.stack)?;
        remove(ctx, &settings.stack, &left, false)?;
    }
    status(started?)
}

/// Runs `docker compose` on the checkout `flux` with the override `overlay` and the
/// variables `env`. Its output goes to standard error, so that standard output keeps only
/// what fpkg reports.
fn compose(
    ctx: &Ctx,
    stack: &str,
    flux: &Path,
    overlay: &str,
    env: &[(&str, Option<String>)],
    args: &[String],
    progress: &str,
) -> Result<()> {
    let mut all = compose_args(stack, flux, progress);
    all.extend(args.iter().cloned());
    let mut c = docker(ctx, &all);
    c.current_dir(flux)
        .env_remove("COMPOSE_PROFILES")
        .stdin(Stdio::piped())
        .stdout(Stdio::from(std::io::stderr()));
    for (key, value) in env {
        match value {
            Some(v) => c.env(key, v),
            None => c.env_remove(key),
        };
    }
    ctx.out.verbose(&format!("override:\n{overlay}"));
    let mut child = c.spawn().map_err(spawn_error)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(overlay.as_bytes())?;
    }
    let code = child.wait()?;
    if !code.success() {
        let what = args
            .iter()
            .find(|a| !a.starts_with('-') && !DATABASES.contains(&a.as_str()))
            .map_or("", String::as_str);
        return Err(exit(
            EXIT_FAILURE,
            format!(
                "docker compose {what} failed ({})",
                code.code()
                    .map_or_else(|| "killed".to_string(), |c| format!("exit {c}"))
            ),
        ));
    }
    Ok(())
}

/// Stops and removes the containers of the stack (the server first, as it depends on the
/// databases), then its networks and, with `volumes`, its volumes.
fn remove(ctx: &Ctx, name: &str, stack: &Stack, volumes: bool) -> Result<(usize, usize, usize)> {
    let (servers, others): (Vec<&Resource>, Vec<&Resource>) = stack
        .containers
        .iter()
        .partition(|c| c.service() == Some(SERVICE));
    for group in [servers, others] {
        let running: Vec<String> = group
            .iter()
            .filter(|c| c.container.as_ref().is_some_and(|s| s.running))
            .map(|c| c.id.clone())
            .collect();
        if !running.is_empty() {
            let mut args = vec!["stop".to_string()];
            args.extend(running);
            run_quietly(ctx, &args)?;
        }
    }
    if !stack.containers.is_empty() {
        let mut args = vec!["rm".to_string(), "-f".into()];
        if volumes {
            args.push("-v".into());
        }
        args.extend(stack.containers.iter().map(|c| c.id.clone()));
        run_quietly(ctx, &args)?;
    }
    if !stack.networks.is_empty() {
        let mut args = vec!["network".to_string(), "rm".into()];
        args.extend(stack.networks.iter().map(|n| n.id.clone()));
        run_quietly(ctx, &args)?;
    }
    let mut removed_volumes = 0;
    if volumes {
        let filter = format!("label={COMPOSE_PROJECT}={name}");
        let listed = docker_output(ctx, &["volume", "ls", "-q", "--filter", &filter])?;
        let names: Vec<String> = listed.split_whitespace().map(str::to_string).collect();
        if !names.is_empty() {
            removed_volumes = names.len();
            let mut args = vec!["volume".to_string(), "rm".into()];
            args.extend(names);
            run_quietly(ctx, &args)?;
        }
    }
    Ok((
        stack.containers.len(),
        stack.networks.len(),
        removed_volumes,
    ))
}

/// Runs `docker` with `args`, keeping its standard output (the ids it names) to itself.
fn run_quietly(ctx: &Ctx, args: &[String]) -> Result<()> {
    let out = docker(ctx, args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(spawn_error)?;
    if !out.status.success() {
        return Err(exit(
            EXIT_FAILURE,
            format!(
                "docker {} failed: {}",
                args.iter().take(2).cloned().collect::<Vec<_>>().join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    Ok(())
}

/// `%g` of a number of seconds, as the report has always written it.
fn seconds(s: f64) -> String {
    if s.fract() == 0.0 && s.abs() < 1e15 {
        format!("{}", s as i64)
    } else {
        format!("{s}")
    }
}

/// `fpkg server wait`: follows the log of the server since it started until Flux has
/// booted and been quiet for a while, or until `timeout`, then prints how the boot went
/// and the report. Returns 1 when it did not boot or the log has errors or warnings.
fn wait(ctx: &Ctx, stack: &str, timeout: f64) -> Result<u8> {
    let (_, server) = server_container(ctx, stack)?;
    let started = started_at(&server);
    let args: Vec<String> = ["logs", "-f", "--since", &started, &server.id]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let (mut child, mut reader) = spawn_merged(docker(ctx, &args))?;
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let pump = std::thread::spawn(move || {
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
    while Instant::now() < deadline {
        if booted_at.is_some() && last_output.elapsed() >= SETTLE {
            break;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(Duration::from_millis(500))) {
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
    let _ = child.kill();
    let _ = child.wait();
    let _ = pump.join();
    let text = String::from_utf8_lossy(&data);
    let boot = Boot::of(&text, || {
        if !stream_open || !running(ctx, &server.id) {
            "the server stopped".to_string()
        } else {
            format!("timed out after {}s", seconds(timeout))
        }
    });
    let report = Report::of(&text);
    if ctx.out.json {
        ctx.emit_json(json!({ "stack": stack, "boot": boot.json(), "report": report.json() }));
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
    let (mut child, mut reader) = spawn_merged(docker(ctx, &args))?;
    let mut data = Vec::new();
    reader.read_to_end(&mut data)?;
    child.wait()?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}

/// `fpkg server errors`.
fn errors(ctx: &Ctx, stack: &str) -> Result<()> {
    let (_, server) = server_container(ctx, stack)?;
    let report = Report::of(&read_log(ctx, &server)?);
    if ctx.out.json {
        ctx.emit_json(json!({ "stack": stack, "report": report.json() }));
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
fn logs(ctx: &Ctx, stack: &str, follow: bool, extra: &[String]) -> Result<()> {
    let (_, server) = server_container(ctx, stack)?;
    let mut args = vec!["logs".to_string(), "--since".into(), started_at(&server)];
    if follow {
        args.push("-f".into());
    }
    args.extend(extra.iter().cloned());
    args.push(server.id.clone());
    let (mut child, mut reader) = spawn_merged(docker(ctx, &args))?;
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
    let host = docker_output(
        ctx,
        &[
            "context",
            "inspect",
            "--format",
            "{{.Endpoints.docker.Host}}",
        ],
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

/// `fpkg server console`.
fn console(ctx: &Ctx, stack: &str, idle: f64, words: &[String]) -> Result<()> {
    let command = words.join(" ");
    let command = command.trim();
    if command.is_empty() || command.contains(['\n', '\r']) {
        return Err(exit(
            EXIT_HUMAN,
            "fpkg server console takes one console command, on one line",
        ));
    }
    let (s, server) = server_container(ctx, stack)?;
    if s.owner() == Owner::Other {
        return Err(not_ours(stack));
    }
    if !server.container.as_ref().is_some_and(|c| c.running) {
        return Err(exit(
            EXIT_FAILURE,
            format!("the server of the stack {stack} is not running"),
        ));
    }
    let marker = console::marker();
    let (output, marked) = type_into(ctx, &server.id, command, &marker, idle)?;
    let answer = console::answer(&output, command, &marker).join("\n");
    if ctx.out.json {
        ctx.emit_json(
            json!({ "stack": stack, "command": command, "answer": answer, "complete": marked }),
        );
    } else {
        println!("{answer}");
    }
    if !marked {
        return Err(exit(
            EXIT_FAILURE,
            format!(
                "no answer from the console within {}s",
                console::ANSWER_WITHIN.as_secs()
            ),
        ));
    }
    Ok(())
}

/// Types `command` into the console of `container`, then the echo of `marker`, and
/// returns what the console printed and whether the marker came.
#[cfg(unix)]
fn type_into(
    ctx: &Ctx,
    container: &str,
    command: &str,
    marker: &str,
    idle: f64,
) -> Result<(String, bool)> {
    let socket = docker_socket(ctx)?;
    let failed = |e: anyhow::Error| exit(EXIT_FAILURE, format!("{e:#}"));
    let mut console = console::Console::attach(&socket, container).map_err(failed)?;
    let reading = console::Reading::new(
        Instant::now(),
        console::ANSWER_WITHIN,
        Duration::from_secs_f64(idle),
    );
    let marked = console
        .run(&console::input(command, marker), marker, reading)
        .map_err(failed)?;
    Ok((
        String::from_utf8_lossy(&console.output).into_owned(),
        marked,
    ))
}

#[cfg(not(unix))]
fn type_into(_: &Ctx, _: &str, _: &str, _: &str, _: f64) -> Result<(String, bool)> {
    Err(exit(
        EXIT_HUMAN,
        "fpkg server console needs a Docker daemon on a Unix socket, which this system does not have",
    ))
}

/// `fpkg server down [--volumes]`.
fn down(ctx: &Ctx, name: &str, volumes: bool) -> Result<()> {
    let stack = Stack::of(ctx, name)?;
    if stack.owner() == Owner::Other {
        return Err(not_ours(name));
    }
    let (containers, networks, removed) = remove(ctx, name, &stack, volumes)?;
    if containers + networks + removed == 0 {
        ctx.out
            .note(&format!("the stack {name} has nothing to remove"));
        return Ok(());
    }
    let mut parts = vec![count(containers, "container"), count(networks, "network")];
    if volumes {
        parts.push(count(removed, "volume"));
    }
    ctx.out
        .status("Removed", &format!("{name} ({})", parts.join(", ")));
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

/// `fpkg server build [--flux <dir>] [args...]`: `docker compose build` of the checkout.
fn build(ctx: &Ctx, flag: Option<&Path>, extra: &[String]) -> Result<()> {
    let project = match ctx.project() {
        Ok(p) => Some(p),
        Err(_) if flag.is_some() && ctx.project_flag.is_none() => None,
        Err(e) => return Err(e),
    };
    let flux = flux_checkout(project.as_ref(), flag)?;
    let config = ctx.config(project.as_ref())?;
    let (stack, env) = match &project {
        Some(p) if p.gamemode => {
            let start = ServerStart {
                stack: ServerStack { stack: None },
                db: None,
                port: None,
                map: None,
                workshop_collection: None,
                flux: None,
                timeout: 0.0,
            };
            let settings = Settings::resolve(&start, ctx.env_flag, &config, &p.id)?;
            let env = compose_env(&p.id, &p.root, &settings);
            (settings.stack, env)
        }
        _ => (
            stack_name(None, &config, Some("build"))?,
            COMPOSE_VARIABLES.iter().map(|v| (*v, None)).collect(),
        ),
    };
    let mut args = vec!["build".to_string()];
    args.extend(extra.iter().cloned());
    ctx.out
        .status("Building", &format!("the image of {}", flux.display()));
    compose(
        ctx,
        &stack,
        &flux,
        &override_file("flux", &[], &[]),
        &env,
        &args,
        "auto",
    )
}

/// `fpkg server list`: the stacks whose server container has fpkg's label.
fn list(ctx: &Ctx) -> Result<()> {
    let ids = docker_output(
        ctx,
        &[
            "ps",
            "-a",
            "-q",
            "--no-trunc",
            "--filter",
            &format!("label={LABEL_PROJECT}"),
        ],
    )?;
    let ids: Vec<&str> = ids.split_whitespace().collect();
    let mut servers = inspect(ctx, "container", &ids)?;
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
