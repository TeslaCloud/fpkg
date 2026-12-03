//! `fpkg`: the package manager for Flux packages.

mod cmd;
mod edit;
mod output;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{CommandFactory, Parser, Subcommand};
use fpkg_core::spec::Env;

use output::{ColorChoice, Out};

/// Exit codes.
pub const EXIT_FAILURE: u8 = 1;
pub const EXIT_HUMAN: u8 = 2;
pub const EXIT_STALE: u8 = 3;
pub const EXIT_VERIFY: u8 = 4;

#[derive(Parser, Debug)]
#[command(
    name = "fpkg",
    version,
    about = "Package manager for Flux packages",
    propagate_version = true
)]
pub struct Cli {
    /// The project directory (default: found by walking up from the current
    /// directory)
    #[arg(long, global = true, value_name = "DIR", help_heading = GLOBAL)]
    pub project: Option<PathBuf>,
    /// The Garry's Mod server folder (its root or its garrysmod/): where
    /// install copies binary modules; outside a project, the server whose
    /// gamemodes install, verify and list process
    #[arg(long, global = true, value_name = "DIR", help_heading = GLOBAL)]
    pub server: Option<PathBuf>,
    /// The registry (default: [registry] default, https://fluxpkg.dev/)
    #[arg(long, global = true, value_name = "URL", help_heading = GLOBAL)]
    pub registry: Option<String>,
    /// What IS_DEVELOPMENT, IS_TEST and IS_PRODUCTION say in the spec sandbox
    /// (default: production); tasks see it as fpkg.env. For fpkg server, the
    /// environment of Flux on the server (default: [server] env, else
    /// development)
    #[arg(
        long,
        global = true,
        value_name = "ENV",
        value_parser = PossibleValuesParser::new(["production", "development", "test"])
            .try_map(|s| parse_env(&s)),
        help_heading = GLOBAL
    )]
    pub env: Option<Env>,
    /// Use the cache only (a file:// registry is read as well); fail with the
    /// ids it lacks
    #[arg(long, global = true, help_heading = GLOBAL)]
    pub offline: bool,
    /// Machine-readable output
    #[arg(long, global = true, help_heading = GLOBAL)]
    pub json: bool,
    /// Print only errors and results
    #[arg(short, long, global = true, conflicts_with = "verbose", help_heading = GLOBAL)]
    pub quiet: bool,
    /// Print more detail
    #[arg(short, long, global = true, help_heading = GLOBAL)]
    pub verbose: bool,
    /// Color in messages
    #[arg(long, global = true, value_enum, default_value_t = ColorChoice::Auto, value_name = "WHEN", help_heading = GLOBAL)]
    pub color: ColorChoice,
    #[command(subcommand)]
    pub cmd: Cmd,
}

/// The heading of the options every command takes, after its own.
const GLOBAL: &str = "Global options";

fn parse_env(s: &str) -> Result<Env, String> {
    s.parse()
}

#[derive(Subcommand, Debug)]
pub enum Cmd {
    /// Turn a directory into a project (a root packagespec.lua and packages/);
    /// with a gamemode <name>.txt it is then a gamemode project. `fpkg new`
    /// scaffolds a gamemode project, package, plugin or addon
    Init {
        /// The directory (default: --project, else the current directory)
        dir: Option<PathBuf>,
    },
    /// Scaffold a gamemode project (./<name>/), a package (packages/<name>/
    /// of the project, or ./<name>/ outside one), a Flux plugin (plugins/ of
    /// the project, or ./ outside one) or a Garry's Mod addon (./<name>/)
    New {
        /// What to scaffold
        #[arg(value_enum)]
        kind: NewKind,
        /// Its id, which also names its folder: lowercase letters, digits and
        /// underscores, starting with a letter
        name: String,
        /// Write only the files it needs to load
        #[arg(long)]
        minimal: bool,
        /// The display name (default: the name, capitalized)
        #[arg(long)]
        title: Option<String>,
        /// The constraint on flux, for a gamemode project (default: ~> 0.9)
        #[arg(long, value_name = "CONSTRAINT")]
        flux: Option<String>,
        /// For a gamemode project: leave out the Dockerfile,
        /// docker-compose.yml and .dockerignore, and the Docker section of the
        /// README
        #[arg(long)]
        skip_docker: bool,
    },
    /// Use a local checkout of a package: packages/<id> becomes a symlink to
    /// <dir>. Without <dir>, list the links
    Link {
        /// The checkout, a directory with a packagespec.lua (a relative path
        /// gives a relative link)
        dir: Option<PathBuf>,
        /// The package id (default: the checkout's project id)
        #[arg(long = "as", value_name = "ID")]
        as_id: Option<String>,
        /// Replace an existing link, or a package installed from a registry
        #[arg(long)]
        force: bool,
    },
    /// Remove the link packages/<id>
    Unlink {
        /// The id of the linked package
        id: String,
    },
    /// Packages in the project: id, version, source, path
    List,
    /// Dependency tree with resolved versions
    Tree {
        /// Show only the tree below this package
        id: Option<String>,
    },
    /// Show a manifest: the project's package of that id, else the registry's
    /// newest version (with @version, always the registry's)
    Info {
        /// The package id, with @<version> for a version on the registry
        #[arg(value_name = "ID[@VERSION]")]
        spec: String,
    },
    /// Validate specs (default: the project manifest and every workspace,
    /// linked, nested and path package; --all adds installed registry
    /// packages). Lists the packages with problems, and every one with -v
    Check {
        /// Check only these packages of the project
        ids: Vec<String>,
        /// Also check packages installed from a registry
        #[arg(long)]
        all: bool,
    },
    /// Build the archive and print its path and sha256
    Pack {
        /// The package (default: the one the current directory is in, else
        /// the project root of a project that is not a gamemode)
        id: Option<String>,
        /// Output directory (default: <project>/target/fpkg)
        #[arg(short = 'o', long = "out", value_name = "DIR")]
        out: Option<PathBuf>,
        /// Print the members and the sha256 instead of writing the archive
        #[arg(long)]
        list: bool,
    },
    /// Resolve and write fpkg.lock, keeping locked versions
    Lock,
    /// Re-resolve the given ids (or all) to the newest matching versions
    Update {
        /// The locked packages to update (default: all of them)
        ids: Vec<String>,
    },
    /// Add s.depends to the project manifest (or change its constraint),
    /// lock, install
    Add {
        /// The package id; without a constraint, `~> X.Y` of its newest
        /// version is written
        #[arg(value_name = "ID[@CONSTRAINT]")]
        spec: String,
    },
    /// Remove a dependency from the project manifest, lock, install
    Remove {
        /// The id of the dependency
        id: String,
    },
    /// Write fpkg.lock if it is missing or stale, install the locked registry
    /// packages into packages/, then copy the content/ of every package into a
    /// gamemode project's content/ and their binary modules into the server's
    /// garrysmod/lua/bin/
    Install {
        /// Fail (exit 3) instead of rewriting a missing or stale lock
        #[arg(long)]
        locked: bool,
        /// Replace unmarked directories that the lock has as registry packages,
        /// and overwrite files in content/ or lua/bin/ that fpkg did not write
        #[arg(long)]
        force: bool,
    },
    /// Check that installed packages and the files install copied match
    Verify,
    /// Search the registry
    Search {
        /// Words to look for in package ids, names and summaries
        query: String,
        /// The page of the results
        #[arg(long, default_value_t = 1)]
        page: u32,
    },
    /// Check, pack and upload a package
    Publish {
        /// The package (default: the one the current directory is in, else
        /// the project root of a project that is not a gamemode)
        id: Option<String>,
        /// Do everything but upload
        #[arg(long)]
        dry_run: bool,
        /// Every workspace package whose version is not on the registry, in
        /// dependency order
        #[arg(long)]
        all: bool,
        /// Do not ask for confirmation
        #[arg(long, short = 'y')]
        yes: bool,
        /// Publish even if a dependency is not on the registry (bootstrapping)
        #[arg(long)]
        allow_missing_dependencies: bool,
    },
    /// Yank a version (or --undo a yank)
    Yank {
        /// The version to yank
        #[arg(value_name = "ID@VERSION")]
        spec: String,
        /// Take the yank back
        #[arg(long)]
        undo: bool,
    },
    /// Manage a package's owners
    Owner {
        #[command(subcommand)]
        action: OwnerCmd,
    },
    /// Store a token of the registry, created on its tokens page (which this
    /// opens) and pasted here, or piped to stdin
    Login,
    /// Delete the stored token
    Logout,
    /// Print and open the docs URL of a package
    Docs {
        /// The package id, with @<version> for another than the newest
        #[arg(value_name = "ID[@VERSION]")]
        spec: String,
    },
    /// The download cache
    Cache {
        #[command(subcommand)]
        action: CacheCmd,
    },
    /// Copy the registry packages of this project's fpkg.lock from a registry
    /// into a file:// registry directory
    Mirror {
        /// The registry to copy from
        registry_url: String,
        /// The directory of the file:// registry, created if needed
        dir: PathBuf,
    },
    /// Print the completion script of a shell (bash, zsh, fish, elvish,
    /// powershell) to stdout
    Completions {
        /// The shell
        shell: clap_complete::Shell,
    },
    /// List the tasks of the project, defined by the taskspec.lua files of its
    /// packages: name and description, sorted. Given the exact name of a task, also
    /// what it needs (its prerequisites)
    Tasks {
        /// Also list the tasks that have no description
        #[arg(long)]
        all: bool,
        /// Only the tasks whose name contains this
        pattern: Option<String>,
    },
    /// Run a task of the project in fpkg's Lua runtime, without the game
    /// server. Every word after the task's name belongs to the task, flags
    /// included: KEY=VALUE words are its options, the others its words. fpkg's
    /// own flags go before the task's name (`fpkg -v run db:migrate`, `fpkg
    /// --env test run db:migrate`). `fpkg <task>` is the same, for a name that
    /// is not one of fpkg's commands
    Run {
        /// The task, such as db:migrate, then its options (KEY=VALUE) and words
        #[arg(
            required = true,
            num_args = 1..,
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "TASK"
        )]
        words: Vec<String>,
    },
    /// The development server of a gamemode project: a Garry's Mod server in
    /// Docker that runs the project with its packages from where they resolve
    /// on the host, through the docker-compose.yml of the project's flux
    /// checkout. Each stack is a Compose project of its own (--stack), so that
    /// several run side by side
    Server {
        #[command(subcommand)]
        action: ServerCmd,
    },
    /// A task name used as a command: `fpkg db:migrate STEP=2`
    #[command(external_subcommand)]
    External(Vec<String>),
}

/// What `fpkg server` does.
#[derive(Subcommand, Debug)]
pub enum ServerCmd {
    /// Start the stack afresh, wait until Flux has booted and report the Lua
    /// errors and lua_shared warnings of the boot (exit 1 when there are any, or
    /// when the server did not boot)
    Up {
        #[command(flatten)]
        start: ServerStart,
    },
    /// Follow the log until Flux has booted, then report its Lua errors and
    /// lua_shared warnings (exit 1 when there are any, or when the server did
    /// not boot)
    Wait {
        #[command(flatten)]
        stack: ServerStack,
        /// How long to wait for the boot, in seconds
        #[arg(long, value_name = "SECONDS", default_value_t = 300.0, value_parser = seconds)]
        timeout: f64,
    },
    /// Report the Lua errors and lua_shared warnings of the log since the
    /// server started, without waiting (exit 1 when there are any)
    Errors {
        #[command(flatten)]
        stack: ServerStack,
    },
    /// The log of the server since it started, without colors. The words after
    /// the options are passed to docker logs (--tail 50, --timestamps)
    Logs {
        #[command(flatten)]
        stack: ServerStack,
        /// Keep printing what the server prints, until Ctrl+C
        #[arg(short, long)]
        follow: bool,
        /// Options of docker logs
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<String>,
    },
    /// Type a command into the server console and print what it answers
    /// (`status`, `lua_run print(1)`). Every word after the options is the
    /// command's
    Console {
        #[command(flatten)]
        stack: ServerStack,
        /// After the answer, also take what the console prints until it has
        /// been quiet this long, which catches answers that come from database
        /// callbacks
        #[arg(long, value_name = "SECONDS", default_value_t = 1.0, value_parser = seconds)]
        idle: f64,
        /// The console command
        #[arg(
            required = true,
            num_args = 1..,
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "COMMAND"
        )]
        command: Vec<String>,
    },
    /// Start the stack afresh, wait and report as up does, then remove the
    /// stack (its volumes stay). Ctrl+C or SIGTERM removes it as well, and
    /// exits 130
    Check {
        #[command(flatten)]
        start: ServerStart,
    },
    /// Print the Compose configuration that up would start the stack with
    /// (docker compose config), without starting it; a port up would refuse
    /// is a warning
    Config {
        #[command(flatten)]
        start: ServerStart,
    },
    /// Stop and remove the stack: its containers and its network
    Down {
        #[command(flatten)]
        stack: ServerStack,
        /// Also delete the volumes fpkg created for it from this checkout: the
        /// databases and everything else the server keeps, and what they hold
        /// is lost
        #[arg(long)]
        volumes: bool,
    },
    /// Build the development image of the flux checkout, which its stacks run
    /// (docker compose build). The words after the options are passed to docker
    /// compose build (--no-cache-filter lua_shared)
    Build {
        /// The flux checkout whose Dockerfile.dev to build (default: where
        /// packages/flux of the project resolves)
        #[arg(long, value_name = "DIR")]
        flux: Option<PathBuf>,
        /// Options of docker compose build
        #[arg(
            trailing_var_arg = true,
            allow_hyphen_values = true,
            value_name = "ARGS"
        )]
        args: Vec<String>,
    },
    /// The stacks that fpkg server started, running or not: stack, state,
    /// port, database and project
    List,
}

/// The stack a `fpkg server` command works on.
#[derive(clap::Args, Debug)]
pub struct ServerStack {
    /// The Docker Compose project of the stack (default: [server] stack, else
    /// fpkg-<project id>-<hash of the project directory>)
    #[arg(long, value_name = "NAME")]
    pub stack: Option<String>,
}

/// The database of a stack.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Database {
    Sqlite,
    Postgres,
    Mariadb,
}

impl Database {
    /// Its name, which is also the profile of the compose file that starts it.
    pub fn as_str(self) -> &'static str {
        match self {
            Database::Sqlite => "sqlite",
            Database::Postgres => "postgres",
            Database::Mariadb => "mariadb",
        }
    }
}

/// How `fpkg server up` and `check` start the stack.
#[derive(clap::Args, Debug)]
pub struct ServerStart {
    #[command(flatten)]
    pub stack: ServerStack,
    /// The database (default: [server] db, else sqlite)
    #[arg(long, value_enum)]
    pub db: Option<Database>,
    /// The port of the server on the host (default: [server] port, else the
    /// port the stack had, else the first from 27115 that no container
    /// publishes)
    #[arg(long)]
    pub port: Option<u16>,
    /// The map to start on (default: [server] map, else the compose file's,
    /// gm_construct)
    #[arg(long)]
    pub map: Option<String>,
    /// The Workshop collection the server downloads and mounts, empty for none
    /// (default: [server] workshop_collection, else the compose file's)
    #[arg(long, value_name = "ID")]
    pub workshop_collection: Option<String>,
    /// The flux checkout to run as packages/flux (default: where packages/flux
    /// of the project resolves)
    #[arg(long, value_name = "DIR")]
    pub flux: Option<PathBuf>,
    /// How long to wait for the boot, in seconds
    #[arg(long, value_name = "SECONDS", default_value_t = 300.0, value_parser = seconds)]
    pub timeout: f64,
}

/// A number of seconds, from 0 to a year.
fn seconds(s: &str) -> Result<f64, String> {
    match s.trim().parse::<f64>() {
        Ok(v) if (0.0..=31_536_000.0).contains(&v) => Ok(v),
        _ => Err(format!(
            "'{s}' is not a number of seconds from 0 to 31536000"
        )),
    }
}

/// What `fpkg new` scaffolds.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewKind {
    /// A gamemode project: a gamemode built on Flux, which depends on flux
    Project,
    /// A Flux package
    Package,
    /// A Flux plugin
    Plugin,
    /// A Garry's Mod addon that runs without Flux
    Addon,
}

#[derive(Subcommand, Debug)]
pub enum OwnerCmd {
    /// Add an owner (who can publish and yank)
    Add {
        /// The package id
        id: String,
        /// The owner's login on the registry
        login: String,
    },
    /// Remove an owner
    Remove {
        /// The package id
        id: String,
        /// The owner's login on the registry
        login: String,
    },
    /// List the owners
    List {
        /// The package id
        id: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum CacheCmd {
    /// Delete the cache
    Clean,
    /// Print the cache directory
    Dir,
}

/// The subcommand that `--project` took as its value (`fpkg --project install`).
fn subcommand_taken_by_project() -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    let command = Cli::command();
    args.windows(2)
        .find(|w| w[0] == "--project" && command.find_subcommand(&w[1]).is_some())
        .map(|w| w[1].clone())
}

/// The hidden subcommand that evaluates one spec in a child process
/// (fpkg_core::spec's process evaluator). Handled before clap.
const EVAL_SPEC: &str = "__eval-spec";

fn main() -> ExitCode {
    let mut args = std::env::args_os();
    let _ = args.next();
    if args.next().is_some_and(|a| a == EVAL_SPEC) {
        let request = args.next().and_then(|a| a.into_string().ok());
        return ExitCode::from(fpkg_core::spec::child_main(request.as_deref()).clamp(0, 255) as u8);
    }
    if let Ok(exe) = std::env::current_exe() {
        fpkg_core::spec::set_evaluator(fpkg_core::spec::Evaluator::Process {
            program: exe,
            args: vec![EVAL_SPEC.into()],
        });
    }
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(e) => {
            if e.kind() == clap::error::ErrorKind::MissingSubcommand
                && let Some(name) = subcommand_taken_by_project()
            {
                eprintln!(
                    "error: --project took '{name}' as its directory; give the directory first: fpkg --project <dir> {name}"
                );
                return ExitCode::from(EXIT_HUMAN);
            }
            e.exit()
        }
    };
    let out = Out::new(cli.color, cli.quiet, cli.verbose, cli.json);
    match cmd::run(cli, out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            let code = cmd::exit_code(&e);
            cmd::print_error(&out, &e);
            ExitCode::from(code)
        }
    }
}
