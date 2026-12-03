//! Configuration: user config, project config, `FPKG_<SECTION>_<KEY>` variables
//! (plus `FPKG_REGISTRY`, `FPKG_OFFLINE`), then flags, each overriding the last.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::registry::{DEFAULT_REGISTRY, NetOptions};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{path}: {message}")]
    File { path: PathBuf, message: String },
    #[error("environment variable {name}: {message}")]
    Env { name: String, message: String },
    #[error("{0}")]
    Invalid(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// `[registry] default`
    pub registry: String,
    /// `[net] offline`
    pub offline: bool,
    /// `[net] retries`
    pub retries: u32,
    /// `[net] timeout_seconds`
    pub timeout_seconds: u64,
    /// `[pack] compression`: the deflate level.
    pub compression: i64,
    pub cache_dir: PathBuf,
    pub config_dir: PathBuf,
    /// The registries `FPKG_TOKEN` may be sent to: the built-in or user-config
    /// default, `FPKG_REGISTRY` and `--registry`, so a project config cannot
    /// collect CI tokens.
    pub env_token_registries: Vec<String>,
    /// `[server]`: the settings of the development server.
    pub server: ServerConfig,
}

/// `[server]`, the settings of `fpkg server`, each `None` when no layer sets it. Each is
/// kept as the text it was given (a number or a boolean as its decimal or `true`/`false`)
/// and checked by `fpkg server`, so that a wrong value stops only that command; a key
/// that `[server]` does not have is an error, as in every section.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServerConfig {
    /// `stack`: the Docker Compose project the stack runs as.
    pub stack: Option<String>,
    /// `port`: the port on the host.
    pub port: Option<String>,
    /// `map`: the map the server starts on.
    pub map: Option<String>,
    /// `workshop_collection`: the Workshop collection the server mounts, empty for none.
    pub workshop_collection: Option<String>,
    /// `db`: the database, `sqlite`, `postgres` or `mariadb`.
    pub db: Option<String>,
    /// `env`: the environment of Flux on the server.
    pub env: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            registry: DEFAULT_REGISTRY.to_string(),
            offline: false,
            retries: 3,
            timeout_seconds: 30,
            compression: 6,
            cache_dir: cache_dir(),
            config_dir: config_dir(),
            env_token_registries: Vec::new(),
            server: ServerConfig::default(),
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    registry: Option<RegistrySection>,
    net: Option<NetSection>,
    pack: Option<PackSection>,
    server: Option<ServerSection>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct RegistrySection {
    default: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct NetSection {
    offline: Option<bool>,
    retries: Option<u32>,
    timeout_seconds: Option<u64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct PackSection {
    compression: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ServerSection {
    stack: Option<Text>,
    port: Option<Text>,
    map: Option<Text>,
    workshop_collection: Option<Text>,
    db: Option<Text>,
    env: Option<Text>,
}

/// A value of `[server]`: any TOML scalar, kept as text for `fpkg server` to check.
#[derive(Deserialize)]
#[serde(untagged)]
enum Text {
    String(String),
    Integer(i64),
    Float(f64),
    Bool(bool),
}

impl Text {
    fn into_string(self) -> String {
        match self {
            Text::String(s) => s,
            Text::Integer(n) => n.to_string(),
            Text::Float(n) => n.to_string(),
            Text::Bool(b) => b.to_string(),
        }
    }
}

/// Values given as flags; `None` keeps the configured value.
#[derive(Clone, Debug, Default)]
pub struct Flags {
    pub registry: Option<String>,
    pub offline: Option<bool>,
}

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

fn env_dir(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// `~/.config/fpkg` (or `$XDG_CONFIG_HOME/fpkg`, or `$FPKG_CONFIG_DIR`), macOS included.
pub fn config_dir() -> PathBuf {
    env_dir("FPKG_CONFIG_DIR")
        .or_else(|| env_dir("XDG_CONFIG_HOME").map(|d| d.join("fpkg")))
        .unwrap_or_else(|| home().join(".config").join("fpkg"))
}

/// `~/.cache/fpkg` (or `$XDG_CACHE_HOME/fpkg`, or `$FPKG_CACHE_DIR`).
pub fn cache_dir() -> PathBuf {
    env_dir("FPKG_CACHE_DIR")
        .or_else(|| env_dir("XDG_CACHE_HOME").map(|d| d.join("fpkg")))
        .unwrap_or_else(|| home().join(".cache").join("fpkg"))
}

fn parse_bool(name: &str, v: &str) -> Result<bool, ConfigError> {
    match v.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" | "" => Ok(false),
        other => Err(ConfigError::Env {
            name: name.into(),
            message: format!("'{other}' is not a boolean"),
        }),
    }
}

/// Sets `field` to what a later layer gives, when it gives anything.
fn replace<T>(field: &mut Option<T>, value: Option<T>) {
    if value.is_some() {
        *field = value;
    }
}

fn env(names: &[&str]) -> Option<(String, String)> {
    names
        .iter()
        .find_map(|n| std::env::var(n).ok().map(|v| (n.to_string(), v)))
}

impl Config {
    /// Loads every layer. `project_root` adds the project config.
    pub fn load(project_root: Option<&Path>, flags: &Flags) -> Result<Config, ConfigError> {
        let mut c = Config::default();
        c.apply_file(&c.config_dir.join("config.toml"))?;
        let mut trusted = vec![c.registry.clone()];
        if let Some(root) = project_root {
            c.apply_file(&root.join(".fpkg").join("config.toml"))?;
        }
        c.apply_env()?;
        if let Some((_, v)) =
            env(&["FPKG_REGISTRY_DEFAULT", "FPKG_REGISTRY"]).filter(|(_, v)| !v.is_empty())
        {
            trusted.push(v);
        }
        if let Some(r) = &flags.registry {
            c.registry = r.clone();
            trusted.push(r.clone());
        }
        c.env_token_registries = trusted.iter().map(|u| registry_key(u)).collect();
        if let Some(o) = flags.offline {
            c.offline = c.offline || o;
        }
        c.validate()?;
        Ok(c)
    }

    fn apply_file(&mut self, path: &Path) -> Result<(), ConfigError> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(ConfigError::File {
                    path: path.into(),
                    message: e.to_string(),
                });
            }
        };
        let f: FileConfig = toml::from_str(&text).map_err(|e| ConfigError::File {
            path: path.into(),
            message: e.to_string(),
        })?;
        if let Some(r) = f.registry.and_then(|r| r.default) {
            self.registry = r;
        }
        if let Some(n) = f.net {
            if let Some(v) = n.offline {
                self.offline = v;
            }
            if let Some(v) = n.retries {
                self.retries = v;
            }
            if let Some(v) = n.timeout_seconds {
                self.timeout_seconds = v;
            }
        }
        if let Some(v) = f.pack.and_then(|p| p.compression) {
            self.compression = v;
        }
        if let Some(s) = f.server {
            let server = &mut self.server;
            for (field, value) in [
                (&mut server.stack, s.stack),
                (&mut server.port, s.port),
                (&mut server.map, s.map),
                (&mut server.workshop_collection, s.workshop_collection),
                (&mut server.db, s.db),
                (&mut server.env, s.env),
            ] {
                replace(field, value.map(Text::into_string));
            }
        }
        Ok(())
    }

    fn apply_env(&mut self) -> Result<(), ConfigError> {
        if let Some((_, v)) =
            env(&["FPKG_REGISTRY_DEFAULT", "FPKG_REGISTRY"]).filter(|(_, v)| !v.is_empty())
        {
            self.registry = v;
        }
        if let Some((n, v)) = env(&["FPKG_NET_OFFLINE", "FPKG_OFFLINE"]) {
            self.offline = parse_bool(&n, &v)?;
        }
        let num = |names: &[&str]| -> Result<Option<i64>, ConfigError> {
            match env(names) {
                None => Ok(None),
                Some((n, v)) => v
                    .trim()
                    .parse::<i64>()
                    .map(Some)
                    .map_err(|_| ConfigError::Env {
                        name: n,
                        message: format!("'{v}' is not a number"),
                    }),
            }
        };
        if let Some(v) = num(&["FPKG_NET_RETRIES"])? {
            self.retries = v.clamp(0, 100) as u32;
        }
        if let Some(v) = num(&["FPKG_NET_TIMEOUT_SECONDS"])? {
            self.timeout_seconds = v.max(1) as u64;
        }
        if let Some(v) = num(&["FPKG_PACK_COMPRESSION"])? {
            self.compression = v;
        }
        let server = &mut self.server;
        for (name, field) in [
            ("FPKG_SERVER_STACK", &mut server.stack),
            ("FPKG_SERVER_PORT", &mut server.port),
            ("FPKG_SERVER_MAP", &mut server.map),
            (
                "FPKG_SERVER_WORKSHOP_COLLECTION",
                &mut server.workshop_collection,
            ),
            ("FPKG_SERVER_DB", &mut server.db),
            ("FPKG_SERVER_ENV", &mut server.env),
        ] {
            replace(field, std::env::var(name).ok());
        }
        Ok(())
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if !(0..=9).contains(&self.compression) {
            return Err(ConfigError::Invalid(format!(
                "[pack] compression is {}; deflate levels are 0 to 9",
                self.compression
            )));
        }
        if self.timeout_seconds == 0 {
            return Err(ConfigError::Invalid(
                "[net] timeout_seconds must be at least 1".into(),
            ));
        }
        Ok(())
    }

    /// Whether `FPKG_TOKEN` may be sent to `registry` (see
    /// `env_token_registries`).
    pub fn env_token_allowed(&self, registry: &str) -> bool {
        let key = registry_key(registry);
        self.env_token_registries.iter().any(|k| k == &key)
    }

    pub fn net(&self) -> NetOptions {
        NetOptions {
            retries: self.retries,
            timeout: Duration::from_secs(self.timeout_seconds),
        }
    }

    pub fn credentials_path(&self) -> PathBuf {
        self.config_dir.join("credentials.toml")
    }
}

/// A registry URL as compared for token scoping.
fn registry_key(url: &str) -> String {
    crate::registry::normalize_url(url).unwrap_or_else(|_| crate::lockfile::normalize_registry(url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_token_is_scoped() {
        let t = tempfile::tempdir().unwrap();
        let project = t.path().join("project");
        std::fs::create_dir_all(project.join(".fpkg")).unwrap();
        std::fs::write(
            project.join(".fpkg/config.toml"),
            "[registry]\ndefault = \"https://collector.example/\"\n",
        )
        .unwrap();
        // Without the environment's own FPKG_REGISTRY, the user default is
        // https://fluxpkg.dev/ unless the user config says otherwise.
        let mut c = Config {
            config_dir: t.path().join("none"),
            ..Config::default()
        };
        c.env_token_registries = vec![registry_key(DEFAULT_REGISTRY)];
        c.apply_file(&project.join(".fpkg/config.toml")).unwrap();
        assert_eq!(c.registry, "https://collector.example/");
        assert!(
            !c.env_token_allowed(&c.registry),
            "a project-config registry does not get FPKG_TOKEN"
        );
        assert!(c.env_token_allowed("https://fluxpkg.dev"));
        assert!(c.env_token_allowed("https://fluxpkg.dev/api/v1/"));
        // Named by a flag, it does.
        let flags = Flags {
            registry: Some("https://collector.example/".into()),
            offline: None,
        };
        let loaded = Config::load(Some(&project), &flags).unwrap();
        assert!(loaded.env_token_allowed("https://collector.example/"));
    }

    #[test]
    fn layers() {
        let t = tempfile::tempdir().unwrap();
        let user = t.path().join("user");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::write(user.join("config.toml"), "[registry]\ndefault = \"https://a.example/\"\n[net]\nretries = 5\n[pack]\ncompression = 9\n").unwrap();
        let project = t.path().join("project");
        std::fs::create_dir_all(project.join(".fpkg")).unwrap();
        std::fs::write(
            project.join(".fpkg/config.toml"),
            "[registry]\ndefault = \"https://b.example/\"\n",
        )
        .unwrap();
        let mut c = Config {
            config_dir: user.clone(),
            ..Config::default()
        };
        c.apply_file(&user.join("config.toml")).unwrap();
        assert_eq!(
            (c.registry.as_str(), c.retries, c.compression),
            ("https://a.example/", 5, 9)
        );
        c.apply_file(&project.join(".fpkg/config.toml")).unwrap();
        assert_eq!(c.registry, "https://b.example/");
        assert_eq!(c.retries, 5);
        std::fs::write(project.join(".fpkg/config.toml"), "[net]\nretry = 1\n").unwrap();
        assert!(c.apply_file(&project.join(".fpkg/config.toml")).is_err());
        c.compression = 12;
        assert!(c.validate().is_err());
    }

    #[test]
    fn server_section_layers() {
        let t = tempfile::tempdir().unwrap();
        let user = t.path().join("user.toml");
        std::fs::write(
            &user,
            "[server]\nstack = \"mine\"\nport = 27200\nworkshop_collection = 1683881254\n",
        )
        .unwrap();
        let project = t.path().join("project.toml");
        std::fs::write(
            &project,
            "[server]\nmap = \"rp_city24_v2\"\nworkshop_collection = \"\"\ndb = \"postgres\"\n",
        )
        .unwrap();
        let mut c = Config::default();
        c.apply_file(&user).unwrap();
        assert_eq!(c.server.workshop_collection.as_deref(), Some("1683881254"));
        c.apply_file(&project).unwrap();
        assert_eq!(
            c.server,
            ServerConfig {
                stack: Some("mine".into()),
                port: Some("27200".into()),
                map: Some("rp_city24_v2".into()),
                workshop_collection: Some(String::new()),
                db: Some("postgres".into()),
                env: None,
            }
        );
        std::fs::write(&project, "[server]\nport = 70000\ndb = true\n").unwrap();
        c.apply_file(&project).unwrap();
        assert_eq!(
            c.server.port.as_deref(),
            Some("70000"),
            "checked by fpkg server"
        );
        assert_eq!(c.server.db.as_deref(), Some("true"));
        std::fs::write(&project, "[server]\nname = \"x\"\n").unwrap();
        assert!(c.apply_file(&project).is_err(), "an unknown key");
    }
}
