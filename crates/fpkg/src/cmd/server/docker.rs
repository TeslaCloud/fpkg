//! The Docker CLI as `fpkg server` uses it: calls that end within a limit, what `docker
//! inspect` says about the containers, networks and volumes of a stack and who started
//! it, the ports that running containers publish, and the configuration Compose resolves
//! from the compose files of a flux checkout.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use serde_json::Value;

use super::super::{Ctx, exit};
use super::{COMPOSE_ONEOFF, COMPOSE_PROJECT, COMPOSE_SERVICE, LABEL_PROJECT, SERVICE, signals};
use crate::EXIT_FAILURE;

/// How long a docker call may take, what the error says of one that takes longer, and
/// whether the call runs in a process group of its own.
#[derive(Clone, Copy, Debug)]
pub struct Limit {
    pub time: Duration,
    pub late: &'static str,
    /// A call in a process group of its own is not ended by a Ctrl+C typed in the
    /// terminal or a signal to fpkg's group, and runs on when fpkg ends; any other ends
    /// with fpkg.
    pub own_group: bool,
}

/// A call that reads or changes the metadata of Docker.
pub const METADATA: Limit = Limit {
    time: Duration::from_secs(30),
    late: "is the Docker daemon up?",
    own_group: false,
};
/// A step of the removal of a stack: stopping or removing its containers, networks or
/// volumes. fpkg decides what happens to it after Ctrl+C, and Docker goes on with one that
/// fpkg stops waiting for.
pub const REMOVAL: Limit = Limit {
    time: Duration::from_secs(90),
    late: "Docker may still be doing it",
    own_group: true,
};

/// `docker` with `args`, printed under `-v`.
pub fn command(ctx: &Ctx, args: &[String]) -> Command {
    ctx.out.verbose(&format!("docker {}", args.join(" ")));
    let mut c = Command::new("docker");
    c.args(args);
    c
}

/// Why `docker` could not be run.
pub fn spawn_error(e: std::io::Error) -> anyhow::Error {
    if e.kind() == std::io::ErrorKind::NotFound {
        exit(
            EXIT_FAILURE,
            "docker is not installed, or not in PATH: the development server runs in Docker",
        )
    } else {
        anyhow!("running docker: {e}")
    }
}

/// The words that say which docker command `args` is: `ps`, `volume rm`, `compose config`.
pub fn what(args: &[String]) -> String {
    let Some(first) = args.first() else {
        return String::new();
    };
    let verb = match first.as_str() {
        "compose" => args.iter().skip(1).find(|a| {
            matches!(
                a.as_str(),
                "config" | "up" | "build" | "pull" | "down" | "create"
            )
        }),
        "volume" | "network" | "image" | "context" => args.get(1),
        _ => None,
    };
    match verb {
        Some(v) => format!("{first} {v}"),
        None => first.clone(),
    }
}

/// Runs `docker` with `args` and waits for it, at most `limit`.
pub fn run(ctx: &Ctx, args: &[String], limit: Limit) -> Result<Output> {
    let mut c = command(ctx, args);
    c.stdin(Stdio::null());
    run_command(c, &what(args), limit)
}

/// Runs `docker` with `args` as `run` does, but stops waiting for it, and kills it, once
/// Ctrl+C or SIGTERM has come: `None` then.
pub fn run_unless_interrupted(ctx: &Ctx, args: &[String], limit: Limit) -> Result<Option<Output>> {
    let mut c = command(ctx, args);
    c.stdin(Stdio::null());
    run_until(c, &what(args), limit, true)
}

/// Runs a prepared `docker` command and waits for it, at most `limit`; one that takes
/// longer is killed and is an error.
pub fn run_command(c: Command, what: &str, limit: Limit) -> Result<Output> {
    run_until(c, what, limit, false)?.ok_or_else(|| anyhow!("docker {what} was interrupted"))
}

/// `run_command`, which gives up on the command after Ctrl+C or SIGTERM when
/// `interruptible`.
fn run_until(
    mut c: Command,
    what: &str,
    limit: Limit,
    interruptible: bool,
) -> Result<Option<Output>> {
    #[cfg(unix)]
    if limit.own_group {
        std::os::unix::process::CommandExt::process_group(&mut c, 0);
    }
    let mut child = c
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(spawn_error)?;
    let stdout = collect(child.stdout.take());
    let stderr = collect(child.stderr.take());
    let deadline = Instant::now() + limit.time;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        signals::notice();
        if interruptible && signals::interrupted() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(exit(
                EXIT_FAILURE,
                format!(
                    "docker {what} did not finish within {}s: {}",
                    limit.time.as_secs(),
                    limit.late
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let rest = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_secs(1));
    Ok(Some(Output {
        status,
        stdout: stdout.recv_timeout(rest).unwrap_or_default(),
        stderr: stderr.recv_timeout(rest).unwrap_or_default(),
    }))
}

/// Reads a stream to its end on a thread of its own, so that a full pipe never blocks the
/// child, and hands over what it read. A grandchild that keeps the pipe open keeps the
/// thread waiting, not the caller.
fn collect(stream: Option<impl Read + Send + 'static>) -> mpsc::Receiver<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    match stream {
        Some(mut s) => {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = s.read_to_end(&mut buf);
                let _ = tx.send(buf);
            });
        }
        None => {
            let _ = tx.send(Vec::new());
        }
    }
    rx
}

/// Runs `docker` with `args` within `limit` and returns its standard output; a failure is
/// an error with what it wrote to standard error.
pub fn output(ctx: &Ctx, args: &[&str], limit: Limit) -> Result<String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let out = run(ctx, &args, limit)?;
    if !out.status.success() {
        return Err(failed(&what(&args), &out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The error for a docker command that failed.
pub fn failed(what: &str, out: &Output) -> anyhow::Error {
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stderr = stderr.trim();
    exit(
        EXIT_FAILURE,
        if stderr.is_empty() {
            format!("docker {what} failed ({})", status_text(out.status))
        } else {
            format!("docker {what} failed: {stderr}")
        },
    )
}

/// `exit N`, or `killed` for a process that a signal ended.
pub fn status_text(status: ExitStatus) -> String {
    status
        .code()
        .map_or_else(|| "killed".to_string(), |c| format!("exit {c}"))
}

/// Waits for a child that runs until it is done, such as `docker compose up`. After
/// Ctrl+C or SIGTERM it asks the child to stop as Ctrl+C would, and kills it 10 seconds
/// later. The Compose plugin, a child of the docker CLI, ends within moments of the CLI;
/// a pause after the kill lets it, so that what lists the stack next sees what it left.
pub fn wait_interruptible(child: &mut std::process::Child) -> Result<ExitStatus> {
    let mut asked: Option<Instant> = None;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        signals::notice();
        if signals::interrupted() {
            match asked {
                None => {
                    signals::forward(child);
                    asked = Some(Instant::now());
                }
                Some(at) if at.elapsed() >= Duration::from_secs(10) => {
                    let _ = child.kill();
                    let status = child.wait()?;
                    std::thread::sleep(Duration::from_secs(2));
                    return Ok(status);
                }
                Some(_) => {}
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A container, a network or a volume, as `docker inspect` describes it.
#[derive(Clone, Debug, Default)]
pub struct Resource {
    /// The id of a container or a network, the name of a volume.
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
    /// One entry of the array `docker inspect` prints: a container, a network or a volume.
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
        let id = match v["Id"].as_str() {
            Some(id) => id.to_string(),
            None => text(&v["Name"]),
        };
        Resource {
            id,
            labels,
            container,
        }
    }

    pub fn service(&self) -> Option<&str> {
        self.labels.get(COMPOSE_SERVICE).map(String::as_str)
    }

    /// The project directory of fpkg's label, when the resource has it.
    pub fn project(&self) -> Option<PathBuf> {
        self.labels.get(LABEL_PROJECT).map(PathBuf::from)
    }

    /// Whether the container was made by `docker compose run`.
    pub fn one_off(&self) -> bool {
        self.labels
            .get(COMPOSE_ONEOFF)
            .is_some_and(|v| v.eq_ignore_ascii_case("true"))
    }
}

/// What kind of resource `docker inspect` describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Container,
    Network,
    Volume,
}

impl Kind {
    fn noun(self) -> &'static str {
        match self {
            Kind::Container => "container",
            Kind::Network => "network",
            Kind::Volume => "volume",
        }
    }

    fn inspect_args(self) -> Vec<String> {
        match self {
            Kind::Container => vec!["inspect".into(), "--type".into(), "container".into()],
            Kind::Network => vec!["inspect".into(), "--type".into(), "network".into()],
            Kind::Volume => vec!["volume".into(), "inspect".into()],
        }
    }
}

/// `docker inspect` of the resources `ids`. Who started a stack is read from what it
/// says, so any failure, or an answer that leaves one out, is an error: a resource that
/// went away in the meantime included, as a stack that changes while fpkg looks at it is
/// no stack to act on.
pub fn inspect(ctx: &Ctx, kind: Kind, ids: &[String]) -> Result<Vec<Resource>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = kind.inspect_args();
    args.extend(ids.iter().cloned());
    let out = run(ctx, &args, METADATA)?;
    let noun = kind.noun();
    if !out.status.success() {
        return Err(exit(
            EXIT_FAILURE,
            format!(
                "docker could not describe the {noun}s of the stack, so fpkg cannot tell who started it (run it again): {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    let parsed: Vec<Value> = serde_json::from_slice(&out.stdout).map_err(|e| {
        exit(
            EXIT_FAILURE,
            format!("docker described the {noun}s of the stack in a way fpkg cannot read: {e}"),
        )
    })?;
    if parsed.len() != ids.len() {
        return Err(exit(
            EXIT_FAILURE,
            format!(
                "docker described {} of the {} {noun}s of the stack, so fpkg cannot tell who started it (run it again)",
                parsed.len(),
                ids.len()
            ),
        ));
    }
    Ok(parsed.iter().map(Resource::from_inspect).collect())
}

/// `docker inspect` of what is left of `ids`, for a listing: one that went away is left
/// out.
pub fn inspect_present(ctx: &Ctx, kind: Kind, ids: &[String]) -> Result<Vec<Resource>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = kind.inspect_args();
    args.extend(ids.iter().cloned());
    let out = run(ctx, &args, METADATA)?;
    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
    Ok(parsed
        .as_array()
        .map(|a| a.iter().map(Resource::from_inspect).collect())
        .unwrap_or_default())
}

/// Who started a stack, from its containers and networks.
#[derive(Debug, PartialEq, Eq)]
pub enum Owner {
    /// It has no container and no network.
    Nobody,
    /// fpkg, for the project at this directory: every container and network has fpkg's
    /// label with it.
    Fpkg(PathBuf),
    /// Someone else: a container or a network lacks fpkg's label, or they name different
    /// projects.
    Other,
}

/// The containers, networks and volumes of a stack.
#[derive(Debug, Default)]
pub struct Stack {
    pub containers: Vec<Resource>,
    pub networks: Vec<Resource>,
    pub volumes: Vec<Resource>,
}

impl Stack {
    /// The resources that carry Compose's label of the project `name`.
    pub fn of(ctx: &Ctx, name: &str) -> Result<Stack> {
        let filter = format!("label={COMPOSE_PROJECT}={name}");
        let ids = |args: &[&str]| -> Result<Vec<String>> {
            Ok(output(ctx, args, METADATA)?
                .split_whitespace()
                .map(str::to_string)
                .collect())
        };
        let containers = ids(&["ps", "-a", "-q", "--no-trunc", "--filter", &filter])?;
        let networks = ids(&["network", "ls", "-q", "--no-trunc", "--filter", &filter])?;
        let volumes = ids(&["volume", "ls", "-q", "--filter", &filter])?;
        Ok(Stack {
            containers: inspect(ctx, Kind::Container, &containers)?,
            networks: inspect(ctx, Kind::Network, &networks)?,
            volumes: inspect(ctx, Kind::Volume, &volumes)?,
        })
    }

    /// Whether it has no container and no network (it may have volumes).
    pub fn is_empty(&self) -> bool {
        self.containers.is_empty() && self.networks.is_empty()
    }

    pub fn owner(&self) -> Owner {
        if self.is_empty() {
            return Owner::Nobody;
        }
        let mut projects = BTreeSet::new();
        for r in self.containers.iter().chain(&self.networks) {
            match r.project() {
                Some(p) => {
                    projects.insert(p);
                }
                None => return Owner::Other,
            }
        }
        match (projects.len(), projects.into_iter().next()) {
            (1, Some(p)) => Owner::Fpkg(p),
            _ => Owner::Other,
        }
    }

    /// The server container: the one of the `flux` service that `docker compose run` did
    /// not make.
    pub fn server(&self) -> Option<&Resource> {
        self.containers
            .iter()
            .find(|c| c.service() == Some(SERVICE) && !c.one_off())
    }

    /// The volumes that fpkg created, with fpkg's label.
    pub fn fpkg_volumes(&self) -> Vec<&Resource> {
        self.volumes
            .iter()
            .filter(|v| v.project().is_some())
            .collect()
    }

    /// The volumes that fpkg did not create.
    pub fn foreign_volumes(&self) -> Vec<&Resource> {
        self.volumes
            .iter()
            .filter(|v| v.project().is_none())
            .collect()
    }

    /// The containers without fpkg's label when each of them is one that `docker compose
    /// run` made, as someone does by hand in a stack fpkg started; else none.
    pub fn stray_one_offs(&self) -> Vec<&Resource> {
        let unlabelled: Vec<&Resource> = self
            .containers
            .iter()
            .filter(|c| c.project().is_none())
            .collect();
        if unlabelled.iter().all(|c| c.one_off()) {
            unlabelled
        } else {
            Vec::new()
        }
    }
}

/// A host port that a running container publishes, with the stack (the Compose project)
/// or else the container that publishes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub port: u16,
    pub stack: Option<String>,
    pub container: String,
}

/// The host ports that running containers publish.
pub fn published_ports(ctx: &Ctx) -> Result<Vec<Published>> {
    let format = format!("{{{{.Label \"{COMPOSE_PROJECT}\"}}}}\t{{{{.Names}}}}\t{{{{.Ports}}}}");
    let listed = output(ctx, &["ps", "--format", &format], METADATA)?;
    Ok(parse_published(&listed))
}

/// The lines of `docker ps --format '<project>\t<names>\t<ports>'`.
pub fn parse_published(listed: &str) -> Vec<Published> {
    let mut found = Vec::new();
    for line in listed.lines() {
        let mut fields = line.splitn(3, '\t');
        let (Some(stack), Some(container), Some(ports)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        for port in host_ports(ports) {
            found.push(Published {
                port,
                stack: (!stack.is_empty()).then(|| stack.to_string()),
                container: container.to_string(),
            });
        }
    }
    found
}

/// The host ports in the Ports column of `docker ps`: `0.0.0.0:27115->27015/udp, [::]:8000-8001->8000-8001/tcp, 27015/tcp`.
pub fn host_ports(ports: &str) -> BTreeSet<u16> {
    let mut found = BTreeSet::new();
    for entry in ports.split(',') {
        let Some((host, _)) = entry.trim().split_once("->") else {
            continue;
        };
        let Some((_, range)) = host.rsplit_once(':') else {
            continue;
        };
        let (from, to) = range.split_once('-').unwrap_or((range, range));
        if let (Ok(from), Ok(to)) = (from.parse::<u16>(), to.parse::<u16>())
            && from <= to
            && to - from < 4096
        {
            found.extend(from..=to);
        }
    }
    found
}

/// What `docker image inspect --format <format>` prints for the image `tag`, or `None`
/// when there is no such image.
fn image_inspect(ctx: &Ctx, tag: &str, format: &str) -> Result<Option<String>> {
    let args: Vec<String> = ["image", "inspect", "--format", format, tag]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let out = run(ctx, &args, METADATA)?;
    if out.status.success() {
        return Ok(Some(
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
        ));
    }
    let stderr = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    if stderr.contains("no such image") || stderr.contains("not found") {
        return Ok(None);
    }
    Err(failed("image inspect", &out))
}

/// The label `label` of the image `tag` (empty when the image does not have it), or `None`
/// when there is no such image.
pub fn image_label(ctx: &Ctx, tag: &str, label: &str) -> Result<Option<String>> {
    let format = format!(
        "{{{{index .Config.Labels {}}}}}",
        serde_json::to_string(label)?
    );
    Ok(
        image_inspect(ctx, tag, &format)?
            .map(|v| if v == "<no value>" { String::new() } else { v }),
    )
}

/// Whether there is an image `tag`.
pub fn image_exists(ctx: &Ctx, tag: &str) -> Result<bool> {
    Ok(image_inspect(ctx, tag, "{{.Id}}")?.is_some())
}

/// What fpkg needs to know of the configuration that Compose resolves from the compose
/// files of a checkout, with every profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposeModel {
    pub services: BTreeMap<String, ServiceModel>,
    /// The networks and the volumes that the stack creates (not the external ones).
    pub networks: Vec<String>,
    pub volumes: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceModel {
    pub image: Option<String>,
    pub build: Option<BuildModel>,
    pub profiles: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BuildModel {
    pub context: PathBuf,
    pub dockerfile: String,
}

impl ComposeModel {
    /// The JSON of `docker compose config --format json`.
    pub fn parse(v: &Value) -> ComposeModel {
        let created = |v: &Value| -> Vec<String> {
            v.as_object()
                .map(|m| {
                    m.iter()
                        .filter(|(_, d)| !d["external"].as_bool().unwrap_or(false))
                        .map(|(k, _)| k.clone())
                        .collect()
                })
                .unwrap_or_default()
        };
        let services = v["services"]
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(name, s)| {
                        let build = s["build"].is_object().then(|| BuildModel {
                            context: PathBuf::from(s["build"]["context"].as_str().unwrap_or(".")),
                            dockerfile: s["build"]["dockerfile"]
                                .as_str()
                                .unwrap_or("Dockerfile")
                                .to_string(),
                        });
                        let profiles = s["profiles"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|p| p.as_str().map(str::to_string))
                                    .collect()
                            })
                            .unwrap_or_default();
                        (
                            name.clone(),
                            ServiceModel {
                                image: s["image"].as_str().map(str::to_string),
                                build,
                                profiles,
                            },
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        ComposeModel {
            services,
            networks: created(&v["networks"]),
            volumes: created(&v["volumes"]),
        }
    }

    /// The services that run on the database `db`: those without a profile, and those of
    /// the profile `db`.
    pub fn started(&self, db: &str) -> Vec<(&String, &ServiceModel)> {
        self.services
            .iter()
            .filter(|(_, s)| s.profiles.is_empty() || s.profiles.iter().any(|p| p == db))
            .collect()
    }
}
