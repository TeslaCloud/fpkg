# fpkg

`fpkg` is the package manager for [Flux](https://github.com/TeslaCloud/flux-ce) packages.
It reads `packagespec.lua` on the same VM family the game uses (the `nl` fork of
LuaJIT, in its sandbox), validates packages, packs them into byte-for-byte reproducible
zip archives, resolves and locks dependencies with version constraints, installs
packages from a registry into `packages/`, verifies them against the lockfile, and
publishes them to the registry at `fluxpkg.dev`. It also links local checkouts in place
of registry packages, copies the packages' game content and binary modules into a
Garry's Mod server, runs the tasks the packages define (`fpkg db:migrate`) in a Garry's
Mod server-side Lua runtime of its own, without starting the game, and runs a project on a
development server in Docker (`fpkg dev up`), with a report of the Lua errors of its boot.

| Path | What it is |
| --- | --- |
| `crates/fpkg-core` | The library: spec evaluation, versions, archives, lockfile, resolver, registries, install/verify, tasks |
| `crates/fpkg-glua` | The task runtime: a Garry's Mod server-side Lua environment without the game |
| `crates/fpkg` | The `fpkg` command line tool |
| `crates/fpkg/templates` | The files `fpkg new` writes, embedded into the binary, with `{{id}}`-style placeholders |
| `tests/fixtures/flux-ce` | The 17 `packagespec.lua` files of flux-ce (the root one is the package `flux`) with stand-in files, used by every test |
| `tests/fixtures/tasks` | A gamemode project with task files in itself and in a package, for the e2e tests of tasks |
| `tests/fixtures/dev` | Logs of the development server, with the reports of their Lua errors and warnings |
| `tests/conformance` | The registry conformance suite |
| `tests/sandbox` | Hostile specs against the process evaluator |
| `tests/e2e` | End-to-end tests of the CLI |
| `server/` | The registry, a Cloudflare Worker (its own README) |

## Installing fpkg

On Linux (x86_64 or aarch64), the install script downloads the latest release, checks it against
the release's `SHA256SUMS` and puts `fpkg` into `~/.local/bin`, or into the directory you give it.
It says what to add to `PATH` when that directory is not in it:

```sh
curl -fsSL https://raw.githubusercontent.com/TeslaCloud/fpkg/master/install.sh | sh
curl -fsSL https://raw.githubusercontent.com/TeslaCloud/fpkg/master/install.sh | sh -s -- /usr/local/bin
```

`FPKG_VERSION=X.Y.Z` in its environment installs that version instead.

By hand, download the archive of your system from the
[releases](https://github.com/TeslaCloud/fpkg/releases): `fpkg-X.Y.Z-linux-x86_64.tar.gz` or
`fpkg-X.Y.Z-linux-aarch64.tar.gz` (a static binary that runs on any Linux) or
`fpkg-X.Y.Z-windows-x86_64.zip`. Each is also there without the version in its name, so
`https://github.com/TeslaCloud/fpkg/releases/latest/download/fpkg-linux-x86_64.tar.gz` is always
the latest. Check it against `SHA256SUMS`, unpack it and put `fpkg` (`fpkg.exe`) into a folder in
your `PATH`:

```sh
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf fpkg-X.Y.Z-linux-x86_64.tar.gz
install -m 755 fpkg-X.Y.Z-linux-x86_64/fpkg ~/.local/bin/
```

With Docker alone, run the image in the project or the server folder:

```sh
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD":/work ghcr.io/teslacloud/fpkg install
```

`-u` makes the files it writes yours. A user that the image knows only by its ID has no home
folder in the container, so `fpkg login` cannot store a token there: give the token to `publish`,
`yank` and `owner` as `-e FPKG_TOKEN=fpk_...` instead.

`fpkg completions <shell>` prints the completion script of `bash`, `zsh`, `fish`, `elvish` or
`powershell`, for example
`fpkg completions bash > ~/.local/share/bash-completion/completions/fpkg`.

fpkg is not on crates.io, since it builds against a checkout of `nl`: to build it yourself, see
[Building from source](#building-from-source).

## Building from source

You need Rust 1.100 (the `rust-version` of the workspace, which the nl crates need) and a checkout
of the `nl` repository next to this one (`../nl`).
mlua builds LuaJIT from the `luajit-src` crate, and the workspace patches that crate
with the nl fork, prepared once into `vendor/luajit-src/` (git-ignored):

```sh
scripts/prepare-nl.sh            # uses ../nl; NL_DIR=/path/to/nl to point elsewhere
cargo build --release            # target/release/fpkg
```

The code is formatted with `cargo fmt` (the default style), which CI checks. The server's
TypeScript is linted with oxlint (`npm run lint` in `server/`), which CI checks as well.

A build without the prepared crate fails at link time on `nl_version_0_1`; that is
intended.

### Container image

`ghcr.io/teslacloud/fpkg` has the prebuilt binary for `linux/amd64` and `linux/arm64`,
statically linked, on Alpine. `.github/workflows/image.yml` publishes it once CI has passed:
`latest` and `sha-<commit>` from master, `X.Y.Z` and `X.Y` from a tag `vX.Y.Z` (which has
to be the version in `Cargo.toml`).

```sh
# In a project or a server folder; FPKG_TOKEN for publish, yank and owner
docker run --rm -u "$(id -u):$(id -g)" -v "$PWD":/work ghcr.io/teslacloud/fpkg install
```

```dockerfile
# In an image of your own: the binary runs on any Linux
COPY --from=ghcr.io/teslacloud/fpkg /usr/local/bin/fpkg /usr/local/bin/fpkg
```

The image keeps its package cache in `/var/cache/fpkg` (mount a volume there to keep it
between runs) and takes `FPKG_TOKEN` and the other `FPKG_*` variables from the environment.
To build it locally, with the `nl` checkout as the build context `nl`:

```sh
scripts/prepare-nl.sh
docker buildx build --build-context nl=../nl -t fpkg .
```

### Releases

The `Release` workflow (`.github/workflows/release.yml`) is run by hand, from the Actions
page or with `gh workflow run release.yml`. It runs CI, builds the binaries and drafts the
GitHub release `vX.Y.Z` of the version in `Cargo.toml` with these files:

| File | What it is |
| --- | --- |
| `fpkg-X.Y.Z-linux-x86_64.tar.gz`, `fpkg-X.Y.Z-linux-aarch64.tar.gz` | The binary of the image, statically linked: it runs on any Linux |
| `fpkg-X.Y.Z-windows-x86_64.zip` | `fpkg.exe` for 64-bit Windows, which needs no DLLs but the system's |
| `fpkg-linux-x86_64.tar.gz`, `fpkg-linux-aarch64.tar.gz`, `fpkg-windows-x86_64.zip` | The same archives without the version in the name, for `releases/latest/download/...` links |
| `SHA256SUMS` | The SHA-256 of each archive |

`install.sh` at the root of the repository installs the Linux archive of the latest published
release (it reads the version from the GitHub API, so a draft is not found).

Running it again replaces the draft; a published release is never touched, so raise the
version first. Publishing the draft creates the tag `vX.Y.Z`, for which the image `X.Y.Z` is
published.

The Windows binary is cross-compiled on Linux with MinGW-w64 (`gcc-mingw-w64-x86-64` on
Debian and Ubuntu, and `rustup target add x86_64-pc-windows-gnu`):

```sh
scripts/prepare-nl.sh
scripts/build-windows.sh         # target/x86_64-pc-windows-gnu/release/fpkg.exe
```

The workflow then runs it on Windows, where it has to pack the archive of a fixture byte for
byte as the Linux binary does. On Windows the spec evaluator has its instruction, wall clock
and output budgets, but not the process limits on CPU time and memory that Unix has.

## Using it

A project is a directory with a root `packagespec.lua`, the project manifest, whose
`s.depends` entries are the direct dependencies. Packages live in its `packages/`. fpkg
finds the project by walking up from the current directory, or takes `--project <dir>`.
There are three kinds:

- A **gamemode project** has a gamemode `<name>.txt` whose first token is `"<name>"` (in
  any case, after `//` comments); the name is the project id. A gamemode built on Flux, such as `hl2rp`, is one, and is the only folder a
  server needs in `garrysmod/gamemodes/`: Flux is the package `flux`, installed with its
  dependencies into `packages/`. The root of a gamemode project is never packed or
  published. A fresh clone (no `packages/`, no lock) is a project already.
- A **monorepo** such as flux-ce has `packages/` and no gamemode `.txt`. Its root manifest
  is a package too, the project id being `s.id` (`s.id = 'flux'`), else the directory
  name. Its workspace packages are the directories in `packages/`.
- A **standalone package project** is a directory with a `packagespec.lua` and nothing
  else, such as the checkout of a binary module (`gmsv_file`). Its root is the package.
  A directory like that inside the `packages/` of an enclosing project is that
  project's package instead.

Dependencies may carry a constraint. Because a Lua call statement cannot be followed by
another expression, the constraint form needs parentheses:

```lua
Package:describe(function(s)
  s.name    = 'My Project'
  s.version = '0.1.0'

  s.depends('flux', '~> 0.9')       -- >= 0.9.0, < 1.0.0
  s.depends 'cable'                 -- any version
end)
```

Constraints are `1.2.3` / `== 1.2.3`, `>= 1.2`, `~> 1.2` (`< 2.0.0`), `~> 1.2.3`
(`< 1.3.0`), `<`, `<=`, `>`, `*`, combined with commas. A pre-release
(`2.0.0-beta`) satisfies a constraint only when the constraint names a pre-release of
the same X.Y.Z (`>= 2.0.0-alpha`); `*` picks one only when the package has no release.
A dependency that names a directory (`s.depends '../shared/foo'`) is a path package.

Next to its `packagespec.lua`, a package (and the project itself) may have a `taskspec.lua`
with the tasks it offers (see [Tasks](#tasks)). It is packed and installed with the package
like any other file.

Specs are evaluated in a child process each (`fpkg __eval-spec`), in the nl sandbox,
with a budget of one million instructions, 2 s of CPU, 512 MiB of memory, 5 s of wall
clock and 1 MiB of output, so a spec that loops, recurses or allocates without bound
fails on its own without taking fpkg down. Inside the spec, `PACKAGE.__path__` is
what Flux sets: `<gamemode>/packages/<id>/` (for a nested package
`<gamemode>/packages/<outer>/packages/<id>/`), where the gamemode is the project id.
`file.Find` with `GAME` sees the project's `content/` and the package's own.

### Scaffolding

`fpkg new <kind> <name>` scaffolds one of four kinds; `<name>` is an id
(`^[a-z][a-z0-9_]{0,63}$`) and `--title` the display name (the name in title case by
default):

- `project`: a gamemode project (a gamemode built on Flux) in `./<name>/` that depends on
  `flux` (`--flux` sets the constraint, `~> 0.9` by default; it is accepted for this kind only): `<name>.txt`, a
  `packagespec.lua` with a commented-out `-- s.depends 'gmsv_pg'` for servers that use
  PostgreSQL (`fpkg add gmsv_pg` uncomments it and drops the comment above it that says so),
  `gamemode/init.lua` and `cl_init.lua`, which include Flux's `boot.lua` (`init.lua` is
  written in the syntax of the stock `lua_shared` and first says in the server console when
  Flux is not installed or the server runs the stock `lua_shared`, which cannot run Flux),
  `<name>.yml` (the `roleplay` profile, the development plugins, two config values and
  commented-out `depends` and `exclude` lists), a README, a `.gitignore` that leaves out the
  installed packages, the local config, `target/` and the task runtime's `.fpkg/garrysmod/`,
  an empty `config/` that Git keeps with its `.gitkeep`, a `.proofreader.yml` with the
  LuaJIT 3.0 style readers of Flux, a
  working `project/` folder (the main file, a client and a server hook, a citizen faction,
  the English phrases and a theme), and the container setup: a `Dockerfile` that bakes
  the checkout with its installed packages into a dedicated server image, a
  `docker-compose.yml` that runs it with the checkout mounted (SQLite, or PostgreSQL and
  MariaDB under profiles), a `.dockerignore` that keeps local config out of the image,
  and the Docker section of the README. `--skip-docker` leaves the container setup out.
- `package`: a Flux package, in `packages/<name>/` of the project the current directory
  (or `--project`) is in, else a standalone package project in `./<name>/` (its spec has
  `s.id`, and it gets a README and a `.gitignore`). Its spec names the main file
  `lib/sh_<name>.lua` and the global `s.global`, the name in PascalCase. In a project
  whose `.gitignore` has the line `/packages/*`, `!/packages/<name>/` is appended so that
  git tracks it. Flux loads it once the project depends on it: `fpkg add <name>`.
- `plugin`: a Flux plugin folder (`plugin.yml`, the main file, a client and a server hook,
  a config key and its phrases) in `plugins/` of the project, else in the current
  directory. A gamemode project loads every plugin in its `plugins/`.
- `addon`: a Garry's Mod addon in `./<name>/` that runs on any gamemode without Flux
  (`addon.json`, `lua/autorun/<name>.lua` and a shared, a client and a server file), and
  is a standalone package project too, so that `fpkg check` and `fpkg pack` work on it.
  fpkg does not bundle dependencies into addons yet.

`--minimal` writes only the files the kind needs to load, never the container setup: for a
gamemode project `<name>.txt`, `packagespec.lua`, the two gamemode files and
`project/sh_project.lua` (which Flux includes unconditionally; without `<name>.yml` the project
loads no plugins),
for a package its spec and main file, for a plugin a single-file `sh_<name>.lua`, for an
addon its spec and the autorun file. `--minimal --skip-docker` is the same.

`fpkg init [dir]` turns an existing directory (`dir`, else `--project`, else the current one)
into a project (a root `packagespec.lua` and `packages/`), without gamemode files. It warns
when the directory is inside another project, which then no longer finds it as its own.

### Workspace, links and nested packages

Every directory in `packages/` without an `.fpkg.toml` marker is a workspace package and
shadows the registry. One that has a `packages/` of its own also provides the packages in
it that have no marker either, one level deep: with flux-ce at `packages/flux`, its `packages/cable/` is the package
`cable` at `packages/flux/packages/cable`. A top-level directory of the same id wins (a
warning in `check`); two nested ones of the same id are an error, and the first outer
directory in id order wins. Nested packages are never replaced or removed by `install`, and
are locked and installed only when something depends on them (a top-level workspace package
always is).

`fpkg link <dir>` points the project at a local checkout: `packages/<id>` becomes a
symlink to `<dir>`, which must have a `packagespec.lua`. The id is `--as`, else the
checkout's project id, so `fpkg link ../flux-ce` links `packages/flux`. A relative `<dir>`
gives a relative link (`packages/flux -> ../../flux-ce`), an absolute one an absolute
link. A symlink is always a workspace package: with flux-ce linked, a project that depends
on `flux` resolves, locks and installs with no registry at all, and a lock that has `flux`
from a registry is merely stale. `link` refuses to replace an installed package unless
`--force` (which also replaces a link), and never deletes a directory that has no marker.
`fpkg unlink <id>` removes the link; `fpkg install` then fetches the registry version (or takes
the package out of the lock when nothing depends on it). A lock written while a package was
linked has it as a local package; `fpkg install --locked` says so once the link is gone, and
`fpkg lock` locks the registry version instead.
`fpkg link` lists the links. Pack and publish a linked package in its own project. On
Windows a directory symlink needs Developer Mode or an elevated prompt.

### Content and binary modules

After the packages are in place, `install` copies, for every package of the lock:

- its `content/**` into the project's `content/`, in a gamemode project (the game mounts
  `gamemodes/<name>/content/`);
- its binary modules into `<server>/garrysmod/lua/bin/`: the files directly in its
  binaries folder whose name ends in `.dll` (Garry's Mod modules are `.dll` on every
  platform). The folder is `s.binaries = '<folder>'`, relative to the package (`bin` by
  default) and has to stay inside it; other files in it, such as `LICENSES.txt`, stay in
  the package. `pack` includes every file directly in the folder `s.binaries` names even
  when `.gitignore` or `.fpkgignore` drops it (build output usually is ignored), and
  refuses an explicit `s.binaries` that holds no `.dll` yet: build the binaries first.
  Of an ignored default `bin/`, it includes the `.dll` files alone.

The server folder is known from `--server <dir>` (the server root or its `garrysmod`),
from running inside the server folder, or because the project was reached as
`<server>/garrysmod/gamemodes/<name>` (also through a symlinked gamemode folder). Without
it, `install` still succeeds and names the packages whose modules it could not place
(`-v` names the files). When the server folder has its binaries, only the modules of their
platforms are copied: `srcds_run_x64` or `bin/linux64/srcds` take `*_linux64.dll`,
`srcds_run` or `bin/linux32/srcds` `*_linux.dll`, `srcds_win64.exe` `*_win64.dll` and
`srcds.exe` `*_win32.dll` (a module whose name ends in no platform is always copied); in a
folder without them, every module is. In a server folder, `install` of a project that locks
`flux` also creates `garrysmod/lua/_flux/`, where Flux writes generated files from its first
boot on.

What was copied is recorded in `packages/.fpkg-files.toml` with its package and
SHA-256; fpkg refuses a record whose paths are not `content/<path>` or `bin/<name>`, and
never writes or removes a file through a symlinked directory (exit 2). Each install writes
missing and changed files, removes recorded files that no package provides any more (unless
they were changed since, which it leaves in place with a warning) and prunes the directories
that became empty. A file that is there but was not written by fpkg and differs is a conflict
(exit 2) unless `--force`; one with the same content is taken over. Two packages that provide
one path with different content are an error. `fpkg verify` checks the recorded files too,
and fails on a file a package provides that was never copied (an install that stopped at a
conflict). `garrysmod/lua/bin/` is shared by the gamemodes of a server: a module that another
project there still records is left in place when this one stops providing it, and a module
another gamemode installed with different content is a conflict that names that gamemode.
`fpkg.lock` and the record are written with mode 0644.

### Server folders

When no project is found from the current directory, `install`, `verify` and `list`
look for a Garry's Mod server tree around it (a `garrysmod` directory with `gamemodes/`,
or a directory with `garrysmod/gamemodes/`), or take `--server <dir>`, and process every
project in `garrysmod/gamemodes/` in name order, each under a heading. One that fails
does not stop the others; the exit code is the highest. A server owner drops the folder of a
gamemode project into `gamemodes/` and runs `fpkg install` anywhere in the server folder.

### Root packages

In a project that is not a gamemode, the root manifest is a package with the project id.
`fpkg pack` and `fpkg publish` without an id at the root take it (as does naming it).
`publish` needs the root's spec to state the id (`s.id = '<id>'`): the name of a directory
is not an id to publish under, and `publish --all` leaves such a root out. The
archive is `<id>/...` with the root directory minus `packages/`, `fpkg.lock`, `.fpkg/`,
`target/` and the fixed exclusions, honoring the root `.fpkgignore`. `publish --all`
publishes it last, after the workspace packages.

### Tasks

A task is Lua that fpkg runs on its own, without a game server: migrating the database,
generating a file, anything a package wants to offer from the command line, after Rake and
`bin/rails db:migrate`.

```sh
fpkg tasks                       # the tasks of the project, with their descriptions
fpkg tasks db:migrate            # one task, with what it needs (its prerequisites)
fpkg db:migrate                  # the same as fpkg run db:migrate
fpkg db:rollback STEP=2
fpkg run generate migration AddRoleToUsers role:string
fpkg --env development db:migrate:status
fpkg -v db:migrate               # with the Lua stack of an error
```

These examples are what Flux's own task files are meant to offer; until the packages of a
project ship `taskspec.lua` files, `fpkg tasks` says there are none.

**Task files.** Any package of the project, and the project itself, may have a
`taskspec.lua` next to its `packagespec.lua`. The project's tasks are those of every file,
loaded in the order Flux includes the packages: depth first along the `s.depends` of each
manifest, in the order they are written, each package after its dependencies, the project's
own file last (`fpkg -v tasks` prints that order). A later file can therefore add
prerequisites and actions to the task of an earlier one. Only the packages the project's
`s.depends` reach are loaded, as Flux loads them: the dependencies of a package marked
`s.clientside` are not followed, a nested package (`packages/<outer>/packages/<id>`) is found
only once `<outer>` has been reached, a cycle is the error `fpkg install` gives, and a
package that is in `packages/` but used by nothing is left out, even when its spec is broken.
A dependency the server would not find (not in `packages/`, nested in a package not reached
yet, or copied in by hand where the lock has a registry package) is named in a warning, and
its tasks are missing. The specs are read as production unless `--env` is given, so a
package a spec adds only `if IS_DEVELOPMENT` is there with `--env development`. A task file
is code of the project, as trusted as the Lua the server runs: it is not sandboxed.

```lua
--- Database tasks of ActiveRecord.

local spec = TASKSPEC

namespace('db', function()
  desc 'Run the pending migrations, or migrate to VERSION=x'
  task('migrate', { 'environment' }, function(args)
    ActiveRecord.Tasks.run('migrate', args.options)
  end)

  namespace('migrate', function()
    desc 'List the migrations and whether they have been run'
    task('status', { 'environment' }, function() ActiveRecord.Tasks.run('migrate:status') end)
  end)
end)

desc 'Boot Flux far enough to use the database'
task('environment', function()
  include(spec.path..'lib/boot.lua')
end)
```

- `namespace(name, fn)` prefixes the tasks defined in `fn` with `name:`; namespaces nest.
- `desc(text)` describes the next task (`desc(nil)` takes a description back). A task
  without a description runs all the same but is listed only by `fpkg tasks --all`.
- `task(name, [prerequisites], [fn])` defines a task, or, when it exists, adds prerequisites
  and an action to it; actions run in the order they were defined. Prerequisites are full
  task names (`'environment'`, `'db:load_config'`), or relative to the namespace when they
  start with `:`; a single one may be a string. Names have no blanks and no `=`, do not
  start with `-` and neither start nor end with `:`, so that no name reads as a flag or an
  option.
- Every task runs at most once per fpkg invocation, its prerequisites first, in order. A
  cycle of prerequisites is an error that names it (`a -> b -> a`), and so is a task that
  invokes a task that is still running, and a prerequisite that no file defines (which
  `fpkg tasks` and `fpkg check` also warn about).
- An action receives `args`: `args.options` holds the `KEY=VALUE` words (keys of letters,
  digits and underscores, upper-cased; values are strings), `args.words` the other words in
  order, `args.name` the task's full name. Prerequisites get the same options and words.
- `Tasks.invoke(name, args)` runs a task (and its prerequisites, once) from Lua, with
  `args = { options = ..., words = ... }`; `Tasks.exists(name)` tells whether it is defined.
  A name that starts with `:` is relative to the namespace of the task that is running,
  inside a coroutine too. A failure that a `pcall` catches, or a coroutine left suspended in
  the middle of a task, leaves nothing behind: the task can be invoked again.
- A task fails by raising an error (`error('message', 0)`, or any Lua error): fpkg prints the
  message and exits 1; `fpkg -v <task>` prints the Lua stack under it, which a second line
  points to for an error raised at a line (not for a deliberate `error('message', 0)`). A
  task also fails (exit 1, `the task finished, but 1 Lua error was reported`) when an
  uncaught Lua error was reported while it ran or while what was due afterwards was
  delivered: an error in a timer, a hook or a callback, a file `include` could not run.
  `ErrorNoHalt` is a message, not a failure. A task that returns without either succeeds.
- While its file runs, `TASKSPEC` is `{ id = <package id>, path = <its LUA path> }`
  (`hl2rp/packages/flux/packages/active_record/`); an action that includes a file of its
  package later captures it in a local: `include(spec.path..'lib/x.lua')`. A path package
  (`s.depends '../shared/x'`) is reached at its path in a stand-alone checkout too.
- `fpkg` holds what the host knows: `fpkg.version`, `fpkg.project` (`{ id, gamemode, path }`,
  `gamemode` being whether the project is a gamemode and `path` `<id>/`), `fpkg.packages`
  (`{ id, path, version }` in load order), `fpkg.env` (the `--env` value when the flag is
  given, else nil: what it means is up to the task files), `fpkg.server` (whether the project
  is in a server tree), `fpkg.wait_until(fn, seconds)` (turns the loop until `fn()` returns a
  true value; false when `seconds` pass first; without `seconds` it waits as long as it
  takes; what `fn` raises goes on as it is) and `fpkg.exit(code)` (ends fpkg at once with
  `code`, a whole number from 0 to 255; anything else is an error).

**Commands.** `fpkg tasks [--all] [PATTERN]` lists the tasks whose name contains `PATTERN`,
sorted, with their descriptions; for the exact name of a task it also shows what the task
needs, on a second line (`needs: environment, db:setup`). `--json` gives name, description,
prerequisites, package and number of actions of each. Standard output is only the listing:
what the task files print while they load goes to standard error. `fpkg run <task>
[words...]` runs one task. Every word after the task's name is the task's, flags included,
in `fpkg run` and in the shorthand alike; fpkg's own flags go before the task's name (`fpkg
-v run db:migrate`, `fpkg --env test db:version`). A first word that is not one of fpkg's
commands is tried as a task (`fpkg db:migrate STEP=2`); fpkg's own commands always win, and
trying costs nothing visible: when the word is not a task, or the task files do not load,
the result is the usual "unrecognized subcommand" error with clap's suggestion among the
commands and the nearest task, nothing is printed by the task files, no warning is given and
nothing is written to disk (a line `note: the project's task files could not be loaded: ...`
says why the task files did not load; outside a project, that tasks need one). Exit codes:
`0` the task succeeded, `1` it (or loading a task file) failed, `2` an unknown task or a
usage error. `fpkg check` reports a `taskspec.lua` that does not compile or fails to load,
and warns about prerequisites that name no task.

**The runtime.** Tasks run on the VM the server runs (the nl fork of LuaJIT with the GLua
syntax and LuaJIT 3.0's extensions), in one state with what a server state has:

- the engine functions, in Rust: `include` (next to the file that is running, then from the
  roots of `LUA`; a missing, empty, broken or failing file is reported as the game reports
  Lua errors, and the including file goes on), `CompileString`, `RunString`, `CompileFile`,
  `AddCSLuaFile` (which does nothing), `print`, `Msg`, `MsgN`, `MsgC` (colors when standard
  output is a terminal), `ErrorNoHalt`, `ErrorNoHaltWithStack`, the clocks (`SysTime`,
  `CurTime` and `RealTime` count seconds since the runtime started, `FrameTime` and
  `engine.TickInterval` are the game's 0.015), `engine.ActiveGamemode`, `file.*`, the engine
  half of `util` (`CRC` as the game's CRC-32, `TableToJSON` and `JSONToTable` as the game
  writes and reads JSON, `KeyValuesToTable` and `TableToKeyValues`, `MD5`, `SHA1`,
  `SHA256`, Base64, `SteamIDTo64`), `timer.*` and `sql.*` on SQLite (the game's result
  shapes: strings and `"NULL"` from `sql.Query`, typed values without the NULL columns from
  `sql.QueryTyped`, `nil` for no rows, `false` and `sql.LastError()` on an error). Their
  errors are strings, as the game's are: `pcall(file.Exists)` gives `bad argument #1 to '?'
  (string expected, got no value)`;
- the game's stock Lua, written for fpkg from its documented behavior: the `string`, `table`
  and `math` extensions (with `math.ease`), the helpers of `util.lua` (`isstring`, `IsValid`,
  `tobool`, `Format`, `Lerp`, `PrintTable`, `SortedPairs`, `type` naming the engine's
  classes, ...), `Color` and its conversions, `hook`, `concommand`, convars and `cvars`,
  `utf8`, `baseclass`, `weapons` and `scripted_ents`;
- `require`, which finds the modules the game loads at startup, the built-in binary modules
  (`file`, gmsv_file's `File`, `pg`, gmsv_pg's PostgreSQL module, and `mysqloo`, MySQLOO's
  MySQL module, see below), and Lua modules in `includes/modules/`;
- harmless stand-ins where a server would talk to clients: `net` sends to nobody,
  `util.AddNetworkString` numbers the names, `resource.*` records nothing, the player list is
  empty, `RunConsoleCommand` runs Lua console commands and sets convars;
- `SERVER` is true, `CLIENT` and `MENU_DLL` false; `io`, `loadstring` and the `os` functions
  that reach the system are gone, as on a server; `debug` and `jit` are there.

What it does not emulate: entities, players, maps, physics, `Vector`, `Angle`, networking,
HTTP and the rest of the game. Every name of the server API it leaves out is a function that
fails with "fpkg's runtime does not implement util.TraceLine" when it is called, and every
library of the server API exists, so that code which only stores such a function at load
time still loads. `game.GetMap()` fails too ("fpkg's runtime has no map"), and so does
`util.IsValidModel`: an empty map name or a model that is never valid would make data be
read or written under the wrong key. Nothing runs between calls: the loop turns in
`fpkg.wait_until`, and once the task returns, until what is due then has run (zero-delay
timers, callbacks), without waiting for later timers. Each turn runs what was posted from
other threads, the timers due when it began and `hook.Run('Think')`. A timer still exists
during its last run, with 0 repetitions left, and `timer.Adjust` with repetitions there
keeps it; one whose function raises an error is removed and the error reported once. The
calls from fpkg's Rust code into Lua that can nest without bound (`include`, `RunString`,
`CompileFile` runs, `require` of a Lua module, the loop's timers and hooks, the `tostring`
of `print`) nest at most 200 deep; a deeper one fails with "stack overflow" instead of
crashing fpkg. `pcall`, `xpcall` and coroutines are LuaJIT's own, unlimited as in the game.

What fpkg writes to a stream that is not a terminal (or to any while `NO_COLOR` is set) has
its well-formed ANSI escape sequences stripped (control sequences, operating system commands
and two-byte escapes; anything else, a lone `ESC` included, stays), so colored messages read
cleanly in logs and CI. Each write is stripped on its own: a sequence split across two
writes passes through.

The database is SQLite opened as the game opens `sv.db`: foreign keys off (a framework that
wants them turns them on), journal mode `delete`, text stored and read byte for byte. The
SQLite in fpkg is newer than the game's (3.26.0), so SQL that needs a newer one (`ALTER
TABLE ... DROP COLUMN`, `RETURNING`, `STRICT` tables, the `->>` operator) works in a task
and fails on the server: keep migrations to what 3.26 has.

**PostgreSQL.** `require('pg')` gives the `pg` of gmsv_pg 2.1.0, written for fpkg over
PostgreSQL's wire protocol, so the database tasks of Flux work when `database.yml` names the
`pg` adapter: its settings are read from the project's `config/database.yml` (or
`database.local.yml`) as on the server. It has what a database layer uses of the module, with
its messages, result shapes and errors: `pg.new_connection`, `connect` (and the fields `host`,
`user`, `password`, `database`, `port`), `query`, `query_prepared`, `prepare`, `unprepare`,
`run` and `set_sync`, `escape`, `quote`, `quote_name`, `escape_bytea`, `unescape`,
`set_encoding`, `disconnect`, `is_open`, `server_version`, `protocol_version`, `pg.version*`
and the listeners (`on`, `once`, `add_listener`, `remove_listeners`). Parameters and results
go as text: a whole number within the 64-bit range is sent as an integer, booleans, numbers and
NULL come back as Lua's, whole numbers beyond 2^53 as strings. Errors read as libpq writes them
(`ERROR:  relation "x" does not exist`, the `LINE 1:` cursor, `DETAIL:`, `HINT:`), with their
fields in `details`. A query runs when `run` is called and blocks until it is over, also an
asynchronous one, and has no time limit of its own, as with libpq (the server's
`statement_timeout` applies); the listeners of an asynchronous one are called from the `Think`
hook `LuaEventEmitterManager_fpkg`, at the next turn of the loop or when Flux's adapter calls
that hook while it waits, never from inside `run`. An error in a listener does not keep the
others from being called, and is reported as one in a timer or a hook is, so the task fails.
`escape`, `quote` and `quote_name` of text that is not plain ASCII raise an error when the
client encoding is a multibyte one other than UTF-8 (`EUC_JP`, `SJIS`, ...). A connection
authenticates with a password in the clear, MD5 or SCRAM-SHA-256, or none (`trust`); it goes
over TCP, or a Unix-domain socket for a `host` that starts with `/` (not on Windows). It is
encrypted as `sslmode` in the `extra` argument of `connect` says, `prefer` by default, with
libpq's retries: `allow` tries in the clear first and with TLS when the server says no,
`prefer` the other way around. `prefer`, `allow` and `require` do not check the server's
certificate, unless `sslrootcert` names a file that exists, whose chain they then check as
libpq does; `verify-ca` checks the chain and `verify-full` the host name too, against the
certificates of the `sslrootcert` file (PEM), which may hold the server's own self-signed
certificate. The host name is looked for in the certificate's subjectAltName only: one with
just a common name fails `verify-full` with a message that says so, where libpq would fall
back to the common name (reissue it with a subjectAltName, or use `verify-ca`). Without
`sslrootcert` both check against the
Mozilla roots that fpkg carries, where libpq would want `~/.postgresql/root.crt`;
`sslrootcert=system` means those roots, goes with `verify-full` only and makes it the default,
as in libpq. `extra` takes `host`, `hostaddr`, `port`, `dbname`, `user`, `password`,
`sslmode`, `sslrootcert`, `requiressl` (`sslmode=require` for `1`), `connect_timeout` (5
seconds unless set), `application_name` and `options`; another key of libpq is an error that
names it. The user is `postgres` unless `connect` or `extra` names one, as in gmsv_pg; libpq's
fallback to the name of the system's user (for an empty `user` in `extra`) is not applied. Not
implemented, and an error that says so when called: `listen`, `unlisten` and notifications,
`cancel`, `activate`, `deactivate`, reconnecting a connection the server ended (what needs it
fails as lost), several hosts in one connection, GSSAPI and SSPI. libpq's environment
variables (`PGHOST`, `PGPASSWORD`, ...) and its password file are not read. A build of
`fpkg-glua` without its `postgres` feature has no `pg`, and `require('pg')` says so.

**MySQL and MariaDB.** `require('mysqloo')` gives the `mysqloo` of MySQLOO 9.7.6 (the version
of Flux's development image, built on MariaDB Connector/C 3.2), written for fpkg over MySQL's
protocol, so the database tasks of Flux work when `database.yml` names the `mysqloo` (or
`mysql`, `mariadb`) adapter. It has the whole Lua API of the module: `mysqloo.connect`, the
constants, the debug counters, the `Database` (`connect`, `wait`, `ping`, `status`,
`disconnect`, `escape`, `setCharacterSet`, `query`, `prepare`, `createTransaction`,
`serverVersion`, `serverInfo`, `hostInfo`, `queueSize`, `abortAllQueries`, `setAutoReconnect`,
`setMultiStatements`, `setCachePreparedStatements`, `setSSLSettings`), the queries (`start`,
`wait`, `isRunning`, `abort`, `error`, `getData`, `lastInsert`, `affectedRows`,
`hasMoreResults`, `getNextResults`, `setOption`, the setters of prepared queries) and the
transactions, with the module's messages and result shapes: rows from 1, by column name
(`OPTION_NUMERIC_FIELDS`: by position), NULL fields absent, of columns with the same name the
last one; integer and floating-point columns as numbers (so a `BIGINT` beyond 2^53 loses its
last digits), `BIT` as the number of its first byte, everything else (`DECIMAL`, dates and
times, strings, `YEAR`, `JSON`) as strings, with prepared queries as with plain ones; the insert
id and the affected rows as libmariadb keeps them (a `SELECT` keeps the last insert id, a
prepared `SELECT` has 2^64-1 affected rows); errors as libmariadb writes them
(`Can't connect to server on '127.0.0.1' (115)`, the server's own messages). A query runs when
it is started, once the database is connected, and blocks until it is over; the callbacks are
called from the `Think` hook `__MySQLOOThinkHook`, by `db:wait()`, `q:wait()` and
`db:disconnect(true)`, never from inside `connect` or `start`, so a query that MySQLOO would
still have in its queue when the next one starts is done already (`queueSize` and `abort` see
only the queries started before `connect`). A connection is made at once: the TCP connection,
the handshake, TLS and authentication together give up after 10 seconds (resolving the host
name aside; MySQLOO waits as long as the system does). Afterwards nothing times out: a query
blocks for as long as the server does not answer. A connection that is lost is made again for
the statement that found out, as MySQLOO does unless `setAutoReconnect(false)`. It
authenticates with `mysql_native_password`, `caching_sha2_password` and `sha256_password` (with
the server's public key when there is no TLS) and goes through a Unix socket for `localhost`.
Any one of the key, the certificate and the CA of `setSSLSettings` turns TLS on; the key and
the certificate together are sent as the client's, and with a CA file the server's chain is
checked against it (the name is not, as libmariadb 3.2 does; a server certificate that is itself
in the file is taken, as OpenSSL takes it). A server without TLS gets a connection in the
clear without an error, as with libmariadb 3.2. What the server sends is bounded before it is
kept: a packet at 1 GiB (`Got packet bigger than 'max_allowed_packet'`), a result set at
65535 columns, its public key at 16384 bits; a packet that cannot be read leaves the connection
broken, to be made again by the next statement. Not implemented, and an error that says so:
`setSSLSettings` with a `capath` or a `cipher`, `LOAD DATA LOCAL INFILE`, the authentication
plugins `client_ed25519`, `auth_gssapi_client` and `mysql_clear_password`, and escaping text that
is not ASCII in a multibyte character set other than UTF-8 (`big5`, `gbk`, `sjis`, ...).
MySQLOO's update check over HTTP is not made. A build of `fpkg-glua` without its `mysql`
feature has no `mysqloo`, and `require('mysqloo')` says so.

**The virtual tree.** The runtime maps the game's paths onto disk. Inside a server
(`<server>/garrysmod/gamemodes/<project>`, or with `--server <dir>`), `garrysmod/` is the
server's: `GAME` is `garrysmod/` with the gamemode's `content/` and the addons, `LUA`
searches `garrysmod/lua/`, then `garrysmod/gamemodes/`, then the addons' `gamemodes/`, then
the addons' `lua/`, `DATA` is `garrysmod/data/` and the database `garrysmod/sv.db`. A
stand-alone checkout `<project>` is `gamemodes/<id>/` (`<id>` being its project id) of a
`garrysmod/` that lives in `<project>/.fpkg/garrysmod/` (`lua/`, `data/`, `sv.db`), created the first time a task
writes there or calls `sql` (the first query opens `sv.db`, which creates it), never by
listing or by a task that only reads files; it gets a `.gitignore` of `*`,
so a project needs no `.gitignore` line for it (the template of `fpkg new project` has `/.fpkg/garrysmod/`
all the same, so that `.fpkg/config.toml` can still be committed). `.fpkg/` itself is not
part of the game's tree: `file.Find`, `file.Exists` and `include` do not see it. Symlinked
packages are followed. Names are found whatever their case, as the game finds them, in every
search path (`file.Read('Gamemodes/HL2RP/readme.md', 'GAME')` reads `README.md`): the path
as written first, then each folder's listing (kept for the life of the process, and read
again after the runtime writes), preferring the entry of that exact name, then the
lower-case one; only ASCII letters are folded. `file.Find` returns names as they are on
disk, sorted byte by byte for `nameasc` and `namedesc` and by the time of the last change
for `dateasc` and `datedesc`; `*` matches any run of characters, ignoring ASCII case. A path component that is not a plain name (a drive such as `C:`,
anything with a `:`) is outside the tree. Writes through `file.*` are confined to `DATA`,
under the game's rules (lower-cased names, as the game writes `A.txt` as `a.txt`, ASCII
names only, its list of extensions); `File.*` reads and writes anywhere under `garrysmod/`
byte for byte as gmsv_file does, keeping the case of names (and not finding a name in
another case) and refusing the names gmsv_file refuses (`..`, `:`, `\`, `$`, `~`, `%`, a
leading `/`).

### Development server

`fpkg dev` runs a gamemode project on a Garry's Mod dedicated server in Docker, for
development: the project and each of its packages are mounted into the container from where
they are on the host, so that the Lua refresh of the server picks up what you save.

```sh
fpkg dev up                      # start the server, wait for Flux, report the Lua errors of the boot
fpkg dev up --db postgres        # with a PostgreSQL server (--db mariadb: MariaDB)
fpkg dev console status          # a command in the server console, and what it answers
fpkg dev console lua_run 'print(engine.ActiveGamemode())'
fpkg dev errors                  # the report of the log since the server started
fpkg dev logs -f
fpkg dev check                   # up, the report, down: exit 1 on a Lua error or warning
fpkg dev down --volumes          # also delete the databases: what they hold is lost
```

The stack is the one Flux defines for development: fpkg drives the `docker-compose.yml` of
the flux checkout that the project's `packages/flux` resolves to (`fpkg link ../flux-ce`), with
its `docker-compose.override.yml` when there is one, through the `docker` CLI, so Docker with
Compose is all it needs. The image is built from the checkout's `Dockerfile.dev`, whose entry
point writes the database and environment settings of the container into the project's
`config/` inside the container. A flux installed from the registry does not ship these files:
link a checkout, or name one with `--flux <dir>` (a worktree of flux-ce, say), which takes the
place of `packages/flux` for that stack without changing the link. On top of the checkout's
compose files fpkg gives Compose an override of its own on standard input, which

- mounts every entry of `packages/` but `flux` (which the compose file mounts) at its place in
  the container, from the folder it resolves to on the host: a link made by `fpkg link` points
  outside the container, so the folder is mounted, not the link. A link that leads nowhere is
  an error (exit 2), since the server would miss the package;
- keeps the SQLite database in a volume of the stack instead of the checkout's `docker/sqlite/`;
- runs the image of the checkout (below);
- labels every container, network and volume of the stack with the project directory, and
  the server container also with the flux checkout and the database.

`fpkg dev config` prints the configuration Compose makes of all this (`docker compose
config`), with the settings `up` would use, and starts nothing; a port `up` would refuse (below)
is a warning, and the configuration shows the port that is set.

**Stacks.** Each stack is a Compose project of its own, `fpkg-<project id>-<hash>` unless
`--stack` or `[dev] stack` names another, where the hash is the first 8 hexadecimal digits
of the SHA-256 of the project directory: each checkout of a project (a worktree, say) has a
stack of its own, and several run side by side. `fpkg dev list` shows the stacks fpkg
started, running or not, with their port, database and project.

fpkg works only on what it started:

- `up`, `check`, `down` and `console` refuse (exit 2) a stack whose containers or networks
  lack its label, such as one started by hand with `docker compose up` or by an older script.
  When the only such containers are ones that `docker compose run` made in a stack of fpkg's,
  the error names them and the `docker rm -f` that removes them once they are done.
- `up` and `check` refuse a stack that runs another project directory, and one whose volumes
  lack the label or were created for another directory, since they would take those volumes
  over. Compose keeps a volume that exists as it was created (it asks whether to recreate it,
  which would lose its data, and fpkg answers no), so fpkg cannot label the volumes of a
  stack that something else created: the error names them, and either `docker volume rm`
  them (what they hold is lost) or choose another `--stack`. They look at the stack again
  after the image step, which can take minutes, and refuse it if it has changed meanwhile,
  so that only the moment before `docker compose up` is left for another start of the stack.
- `down` and `console` refuse a stack that runs another project directory, unless `--stack`
  names it; the error names that directory, where to run them instead.
- `down --volumes` never deletes volumes that were created for another project directory,
  `--stack` or not: it refuses (exit 2) and names the directory, where `fpkg dev down
  --volumes --stack <name>` deletes them. When that checkout is gone, `docker volume rm` deletes them, and
  what they hold is lost.
- `errors`, `wait` and `logs` read any stack, after a line on standard error that names the
  project directory it runs (a warning when that is not the project where fpkg runs).
- An answer from Docker that fpkg cannot read while it checks who started a stack (a failed or
  short `docker inspect`, a daemon that does not answer within 30 seconds) is an error (exit
  1), and nothing is changed. A step of a removal (`docker stop`, `rm`, `network rm`, `volume
  rm`) that takes longer than 90 seconds is an error as well, which names the command that
  finishes the removal; Docker may still be doing it.
- `errors` and `logs` read the log for as long as Docker sends it, with no bound of their own;
  `wait` gives up at its timeout.

**Images.** Each flux checkout runs an image of its own, `<image of the compose file>:fpkg-<hash
of the checkout directory>` (`flux-dev:fpkg-1a2b3c4d`), built from that checkout's Dockerfile and entry point, so that
a stack runs the entry point of the checkout it runs, and building one checkout's image leaves
every other stack's alone. `up` builds the image when it is missing, with a line
that says so and Compose's progress on standard error, and pulls the images of the database
that are missing, before the stack starts and the boot timeout is counted. The image is
labelled with a hash of the checkout's Dockerfile and the files directly in its `docker/`
folder, and `up` warns when they have changed since: `fpkg dev build` rebuilds it. Images
share the layers that are the same: the image of a checkout whose files match another's costs
no disk of its own, and one whose entry point differs only the few kilobytes of the layers
from the entry point on; a change near the top of the Dockerfile copies the 7 GB layer of the
Garry's Mod server. `docker image rm flux-dev:fpkg-<hash>` removes an image no stack runs.

**Ports.** A stack runs on the port that is set (`--port`, `[dev] port`), which no other
stack's running container may publish (exit 2, naming the stack that does); else on the port
it had; else on the first port from 27115 that no running container publishes (up to 27214),
so that a stack does not take 27015, where a server started by hand is. A port that a program
outside Docker holds, or that another `up` takes in the same moment, makes `docker compose up`
fail.

**Commands.**

- `up` removes what is left of the stack (its containers with their anonymous volumes, and its
  network; the named volumes, which hold the databases, stay),
  creates `config/` and `packages/` in the project when they are missing (Docker would create
  them owned by root), starts the stack (`docker compose up -d`, with the profile of the
  database) and waits as `wait` does. `--db` is `sqlite`, `postgres` or `mariadb`; `--map` and
  `--workshop-collection` (empty for none) set what the server starts on and mounts.
- `wait [--timeout S]` follows the log since the server started until Flux prints `Boot
  complete in` and is quiet for 5 seconds, or until the timeout (300 seconds). It prints the
  line in which the entry point names the project, the environment and the database adapter,
  then the boot line, or `Flux did not boot: the server stopped.` (or `timed out after 300s`)
  with the last 30 lines of the log, then a blank line and the report.
- `errors` prints the report of the log since the server started. The report is `No Lua errors
  or lua_shared warnings.`, or `N Lua error(s), M lua_shared warning(s):` and each one after a
  blank line, in the order they first appear; one that repeats is listed once, with `(n times)`
  under it. A Lua error is an `[ERROR]` block with its stack, or text that Flux's `ErrorNoHalt`
  prints on a red background, with the stack after it. A warning is a line that starts with
  `lua_shared: ` or `NL: ` (after an optional `#`), but not the lines in which lua_shared names
  its environment or runs a changed gamemode file again, or a `<file>:<line>:<column>:
  warning: ` line (the line and column in ASCII digits).
- `console [--idle S] <command...>` types the command into the server console through the
  attach endpoint of the Docker API, followed by the `echo` of a marker, and prints what the
  console printed up to the marker (without the echo of the typed lines, which only a console
  on a terminal prints, and without escape sequences), plus what follows until the console has
  been quiet for `--idle` seconds (1), which catches answers that come from database
  callbacks. Every word after the options is the command's, as with `fpkg run`; the command is
  one line without control characters (`^C` would stop the server, `^P^Q` detach from it). It
  fails when the console closes before the marker, or the marker does not come within 15
  seconds, and needs a Docker daemon on a Unix socket (the endpoint of the current Docker
  context), so not on Windows.
- `logs [-f]` prints the log since the server started, without escape sequences and carriage
  returns; the words after the options go to `docker logs` (`--tail 50`, `--timestamps`).
- `check` is `up` followed by the removal of the containers and network that the listing of
  the stack right after its `docker compose up` holds, once Docker still says that they are
  this project's (the named volumes stay), with the exit code of `up`. They are removed when
  `docker compose up` fails as well. When that listing failed, `check` removes what the stack
  holds at the end, after the same check.
- `down [--volumes]` stops the server, then the database containers, and removes them with
  their anonymous volumes, and the network of the stack; the named volumes, which hold the
  databases, stay. `--volumes` also deletes the volumes fpkg created for the stack from this
  checkout, and what they hold is lost: the databases, the server's data and the Workshop
  downloads. It leaves volumes that lack its label, with a warning, and refuses (exit 2) a
  stack that has only such volumes, or volumes created for another project directory.
- `build [--flux DIR] [args...]` builds the image of the checkout (`docker compose build`, with
  the words after the options: `--pull` asks for newer base images). Every build takes the
  newest binary modules, their packages and build of Flux's `lua_shared.so`, and downloads only
  those that have changed.

Ctrl+C or SIGTERM during `up`, `check` or `down` ends the step under way and exits 130, and a
line on standard error says what fpkg finishes before it exits, or that the signal came after
the last step, so that nothing was left unfinished. `up` and `check` leave the stack as it was
when the signal comes before they begin to remove what is left of it (an image build stops,
nothing starts); once that removal has begun, they finish it, say what they removed, and start
nothing. During the start or the wait, `up` leaves the stack as it is and `check` removes it. A
removal goes on: its docker commands run in a process group of their own, so a Ctrl+C typed in
the terminal does not end them, and a stop that the signal cut short is followed by
`docker rm -f`. The volumes are the exception: a signal that comes before their deletion begins
leaves them, and `down --volumes` removes the containers and the network and names the volumes
it left and the `fpkg dev down --volumes` that deletes them; once the deletion has begun, it
is finished, and the output says so. The other docker commands (those that read what Docker
has, the build, the start and the log) stay in the process group of fpkg, so that a Ctrl+C or a
signal to the group ends them as well. Another signal at least a second after the first ends
fpkg at once, with a line that names `fpkg dev down` (with the `--stack` given, if one was):
a docker step of a removal that was under way still completes, and nothing more is done. One
that comes sooner counts as the same signal, since `timeout` and a terminal send it to fpkg and
to the processes of its group together. A removal that fails names the `fpkg dev down` that
finishes it, with `--stack <name>` when the command was given `--stack`. On Windows Ctrl+C ends
fpkg as any program.

Exit codes: `up`, `check`, `wait` and `errors` exit 1 when the log has a Lua error or a
lua_shared warning, or the server did not boot; any command exits 1 when the stack is not up,
the server is not running, a Docker command fails or does not answer, or the console does not
answer, 2 for a usage error or what fpkg leaves to a human: a stack or volumes fpkg did not
start or that run another checkout, a port another stack publishes, a project that is not a
gamemode or has no flux checkout, a link that leads nowhere, and 130 after Ctrl+C or SIGTERM
during `up`, `check` or `down`. With `--json`, `up`, `check`, `wait` and `errors` print `{stack, boot,
report}` (`up` and `check` with the `project` and the `port` as well; `boot` with `booted`,
`start`, `boot`, `reason` and `tail`, `report` with `errors`, `warnings` and `entries` of
`kind`, `text` and `count`), `console` prints `{stack, command, answer, complete}` and `list` a
list of stacks.

**Settings.** Each comes from its flag, else the `[dev]` key of the configuration (see
[Configuration](#configuration); an environment variable `FPKG_DEV_<KEY>` overrides the
files), else its default. The values of `[dev]` are checked by `fpkg dev` (a wrong one
is an error of `fpkg dev` alone, exit 2):

| Setting | Flag | `[dev]` key | Default |
| --- | --- | --- | --- |
| The stack (a Compose project name) | `--stack` | `stack` | `fpkg-<project id>-<hash>` |
| The port on the host | `--port` | `port` | the stack's, else the first free from 27115 |
| The database | `--db` | `db` | `sqlite` |
| The environment of Flux | `--env` | `env` | `development` |
| The map | `--map` | `map` | the compose file's, `gm_construct` |
| The Workshop collection, empty for none | `--workshop-collection` | `workshop_collection` | the compose file's |
| The flux checkout | `--flux` | | where `packages/flux` resolves |

The project gives the gamemode and the directory that are mounted (passed to Compose as
`FLUX_PROJECT` and `FLUX_PROJECT_PATH`). fpkg sets these variables of the compose file and
`FLUX_PORT`, `FLUX_ENV`, `FLUX_MAP` and `FLUX_WORKSHOP_COLLECTION` itself, and takes the ones a
setting leaves unset out of the environment of Compose, so that the checkout's `.env` file and
the defaults of the compose file apply rather than whatever the shell has. It sets
`COMPOSE_PROFILES` to nothing, which a `COMPOSE_PROFILES` in the checkout's `.env` does not
override, so that `--db` alone picks the database. Other variables, such as `FLUX_UID`, reach
Compose from the environment. A project's `.fpkg/config.toml` is the place for what every
developer of the project shares (`map`, `workshop_collection`), the user config and the
environment for what is one machine's or one agent's (`stack`, `port`).

**From the flux-server script.** fpkg reads none of the script's variables, and warns of each
that is set, with what takes its place: `FLUX_SERVER_PROJECT` is `--stack` (or
`FPKG_DEV_STACK`), `FLUX_PORT` is `--port`, `FLUX_MAP` is `--map`, `FLUX_ENV` is
`fpkg --env`, `FLUX_WORKSHOP_COLLECTION` is `--workshop-collection` (each also as
`FPKG_DEV_<KEY>`), `FLUX_CE` is `--flux` or `fpkg link`, and `FLUX_PROJECT` and
`FLUX_PROJECT_PATH` are the project (`--project`). While `FLUX_SERVER_PROJECT` is set, `down`
refuses to run without `--stack`, since the stack the variable names is not the one `down`
would remove. The script's stacks lack fpkg's labels, so fpkg leaves them, and their volumes,
as they are: `docker compose -p <name> down` removes such a stack of your own, and
`docker volume rm` deletes its volumes, and what they hold is lost.

### Commands

```
fpkg new project <name> [--minimal] [--skip-docker] [--title t] [--flux c]  a gamemode project in ./<name>/
fpkg new package <name> [--minimal] [--title t]  packages/<name>/ of the project, else ./<name>/
fpkg new plugin <name> [--minimal] [--title t]   a Flux plugin in plugins/ of the project, else ./
fpkg new addon <name> [--minimal] [--title t]    a Garry's Mod addon in ./<name>/
fpkg init [dir]                  add a root packagespec.lua and packages/ to a directory
fpkg link <dir> [--as id] [--force]     use a local checkout as packages/<id>
fpkg link                        list the links: id, target, resolved path, version
fpkg unlink <id>                 remove the link packages/<id>
fpkg list                        packages in the project: id, version, source (workspace, link, link (<outer>), registry+, path+), path
fpkg tree [id]                   dependency tree with resolved versions
fpkg info <id>[@version]         show a manifest (the project's package of that id, else the registry's newest; the registry's with @version)
fpkg check [id...] [--all]       validate specs; default: the project manifest, workspace, linked, nested and path packages; --all adds installed ones
fpkg pack [id] [-o dir]          build the archive (default into target/fpkg/), print path and sha256
fpkg pack [id] --list            print the members and the sha256, write nothing
fpkg lock                        resolve and write fpkg.lock, keeping locked versions
fpkg update [id...]              re-resolve the given ids (or all) to the newest matching versions
fpkg add <id>[@constraint]       add s.depends to the root packagespec.lua (or change its constraint), lock, install
fpkg remove <id>                 the reverse
fpkg install [--locked] [--offline] [--force]  write a missing or stale lock, install, copy content and modules
fpkg verify                      installed packages and copied files match the lock and the record
fpkg search <query> [--page n]
fpkg publish [id] [--dry-run] [--all] [--registry url] [--yes] [--allow-missing-dependencies]
fpkg yank <id>@<version> [--undo]
fpkg owner add|remove|list <id> [login]
fpkg login [--registry url] / fpkg logout
fpkg docs <id>[@version]         print and open the docs URL
fpkg cache clean|dir
fpkg mirror <registry-url> <dir> copy the registry packages of this project's fpkg.lock into a file:// registry
fpkg completions <shell>         print the completion script of bash, zsh, fish, elvish or powershell
fpkg tasks [--all] [pattern]     the tasks of the project's taskspec.lua files, with descriptions (and prerequisites, for an exact name)
fpkg run <task> [words...]       run a task (fpkg's flags before its name); fpkg <task> [words...] is the same
fpkg dev up [--db d] [--stack s] [--port n] [--map m] [--workshop-collection id] [--flux dir] [--timeout s]
                                 start the development server afresh, wait for Flux, report Lua errors and warnings
fpkg dev wait [--timeout s]      follow the log until Flux has booted, then report
fpkg dev errors                  report the Lua errors and warnings of the log since the server started
fpkg dev logs [-f] [args...]     the log since the server started, without colors
fpkg dev console [--idle s] <command...>  type a command into the server console, print its answer
fpkg dev check [...]             up, report, down
fpkg dev config [...]            the Compose configuration up would start the stack with
fpkg dev down [--volumes]        stop and remove the stack (and the volumes fpkg created for it)
fpkg dev build [--flux dir] [args...]  build the image of the flux checkout (docker compose build)
fpkg dev list                    the stacks fpkg dev started: stack, state, port, database, project
```

`fpkg <command> --help` lists the options of a command first, then the global ones.

`check` lists the packages that have problems, each with its errors and warnings, then a
summary; `-v` lists every package, `-q` leaves out the warnings. It also warns about a package
dependency that is not a package of the project, not in `fpkg.lock` and not on the registry
(which it asks only about such an id, and never with `--offline`), with the nearest id it
knows (`did you mean flux?`). A resolution that fails names the nearest id of one that does
not exist, and the versions there are of one that a constraint finds none of.

`add <id>` without a constraint writes `~> X.Y` of the newest version (of a pre-release,
`>= X.Y.Z-pre, < (X+1).0.0`, since only a constraint that names a pre-release allows it). It
resolves what the edited manifest evaluates to before it writes anything, and writes the
manifest in one step. A locked registry package keeps its checksum: when the registry has
another one for the same version, `lock`, `install` and `add` fail, and only `fpkg update <id>`
takes it.

Global flags: `--project <dir>`, `--server <dir>`, `--registry <url>`, `--env
production|development|test` (what `IS_DEVELOPMENT`, `IS_TEST` and `IS_PRODUCTION` say
in the spec sandbox, production when it is not given; tasks see it as `fpkg.env`; for `fpkg
server`, the environment of Flux on the server, development when it is not given), `--offline` (the cache only; a `file://` registry, such as a mirror,
is still read), `--json` (machine-readable output; for several projects of a server, one
object with a `projects` list), `-q`/`-v`, `--color auto|always|never` (stderr and stdout
are colored when each is a terminal).

Spec fields fpkg knows beyond Flux's: `s.id` (the package id; it must match the
directory name of a package, and is the project id of a root without a gamemode `.txt`,
written as a plain `s.id = '<id>'` line, which fpkg reads before evaluating the spec) and
`s.binaries` (above).

Exit codes: `0` success, `1` failure (of a task too), `2` usage (a bad argument or package
id, an unknown task, no project where the command runs, a `--project` or `--server` that does not exist, a package id that
is not one of the project's) or a case that needs a human (an edit `fpkg add`/`remove`
cannot make safely, an unmarked package directory that the lock has as a registry package,
a file in `content/` or `lua/bin/` that fpkg did not write, a symlinked directory there), `3`
the lock is missing or stale under `--locked`, `4` `verify` found a difference.

Typical flows:

```sh
# A new gamemode project
fpkg new project hl2rp --title "HL2 RP" && cd hl2rp
fpkg install                 # flux and its packages into packages/, fpkg.lock (commit it)
fpkg add gmsv_pg             # the PostgreSQL module into packages/; copied to garrysmod/lua/bin
                             # by an install that knows the server folder

# Framework development: a flux-ce checkout instead of the registry version
fpkg link ../flux-ce && fpkg install

# A server
cp -r hl2rp /srv/gmod/garrysmod/gamemodes/
cd /srv/gmod && fpkg install --locked
fpkg verify                  # exit 4 if an installed package or a copied file differs

# Publishing (versions must be written X.Y.Z). A package new to the registry is held
# for a registry admin's approval: fpkg says "Submitted", and until it is approved only
# its owners see it and nothing can depend on it. Later versions publish directly.
fpkg login
fpkg publish cable
fpkg publish --all --yes     # in flux-ce: every package not yet on the registry, in dependency order, flux last
cd ../gmsv_file && fpkg pack --list && fpkg publish

# Air-gapped servers
fpkg mirror https://fluxpkg.dev/ /srv/fpkg-mirror
fpkg install --locked --registry file:///srv/fpkg-mirror/
```

With an explicit `--registry`, `install` fetches every locked archive from that
registry (a mirror); the lockfile's checksums are still what is verified.

Each installed package's `.fpkg.toml` records a hash of every file it was installed
with. `fpkg verify` fails (exit 4) on any changed, extra or missing file, and
`fpkg install` reinstalls such a package and reports it as repaired.

### Configuration

Layers, each overriding the one before: `~/.config/fpkg/config.toml`,
`<project>/.fpkg/config.toml`, environment variables, then flags.

```toml
[registry]
default = "https://fluxpkg.dev/"

[net]
offline = false
retries = 3
timeout_seconds = 30

[pack]
compression = 6

[dev]
stack = "hl2rp-main"
port = 27115
db = "sqlite"
env = "development"
map = "gm_construct"
workshop_collection = "1683881254"
```

Environment variables are `FPKG_<SECTION>_<KEY>` (`FPKG_NET_RETRIES`), with the short
forms `FPKG_REGISTRY` and `FPKG_OFFLINE`. `FPKG_TOKEN` overrides the stored token (for
CI), but is sent only to the registry named by `--registry`, `FPKG_REGISTRY` or the
user config (or the built-in default): a registry that only a project's
`.fpkg/config.toml` names never receives it. `FPKG_CONFIG_DIR` and `FPKG_CACHE_DIR`
move `~/.config/fpkg` and `~/.cache/fpkg`. `SOURCE_DATE_EPOCH` sets the timestamp of
archive members (zip's 1980 epoch otherwise). `FPKG_EVALUATOR` names a spec evaluator
binary for programs that embed `fpkg-core` (the crate builds one, `fpkg-eval-spec`).

Network timeouts (`[net] timeout_seconds`) apply to connecting and to each read or
write, not to a whole download.

Tokens live in `~/.config/fpkg/credentials.toml` (mode `0600`) and are only sent over
HTTPS, or plain HTTP to `localhost`/`127.0.0.1`.

## Testing

```sh
cargo test                                  # unit tests, conformance against a file:// registry, e2e
cargo clippy --all-targets
```

The e2e tests of `fpkg dev` run it against a stand-in for the `docker` CLI (a shell script
first in `PATH` that keeps the containers, networks and volumes of a stack as files and
changes them as Docker would), so they need no Docker; its log reading is checked against
logs and reports in `tests/fixtures/dev/`, and its console against a stand-in for the
attach endpoint on a Unix socket. `FPKG_TEST_DOCKER=1 cargo test -p fpkg --test e2e
real_compose` also checks the override with the real `docker compose config`, which creates
nothing.

The conformance suite always runs against a `FileRegistry` and against a small
reference HTTP server (`tests/support/mock_registry.rs`). `cargo test -p fpkg-core
--test sandbox` runs hostile specs (C recursion, coroutine and `pcall` loops,
exponential tables, memory bombs) against the process evaluator. Against a real server, such as
the Worker under `wrangler dev`, set both variables:

```sh
FPKG_TEST_REGISTRY=http://127.0.0.1:8787/ FPKG_TOKEN=fpk_... \
  cargo test -p fpkg-core --test conformance -- --nocapture
```

`server/scripts/conformance.sh` does this for the Worker.

`cargo test -p fpkg-glua --test gmod_compare` compares the runtime's `string`, `table`,
`math` and `utf8` libraries with the game's own Lua on generated inputs. It is ignored unless
run by hand on a machine with the game, `FPKG_GMOD_LUA` naming its `garrysmod/lua` folder:

```sh
FPKG_GMOD_LUA=~/.local/share/Steam/steamapps/common/GarrysMod/garrysmod/lua \
  cargo test -p fpkg-glua --test gmod_compare -- --ignored --nocapture
```
