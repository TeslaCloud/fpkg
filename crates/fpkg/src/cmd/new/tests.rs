use super::*;

use fpkg_core::spec::{Env, SpecLocation};

fn vars(id: &str, title: &str) -> Vars {
    Vars {
        id: id.into(),
        title: title.into(),
        author: "Jane Doe".into(),
        date: "2026-11-18".into(),
        flux: DEFAULT_FLUX.into(),
        docker: false,
    }
}

/// A title and an author with every character that needs quoting somewhere.
fn tricky(id: &str) -> Vars {
    Vars {
        id: id.into(),
        title: "O'Neil's \"Big\": RP".into(),
        author: "Jo \"JD\" O'Hara: Dev".into(),
        date: "2026-11-18".into(),
        flux: ">= 0.9.1".into(),
        docker: false,
    }
}

fn paths(files: &[(String, String)]) -> Vec<&str> {
    files.iter().map(|(p, _)| p.as_str()).collect()
}

fn file<'a>(files: &'a [(String, String)], path: &str) -> &'a str {
    files
        .iter()
        .find(|(p, _)| p == path)
        .map(|(_, t)| t.as_str())
        .unwrap_or_else(|| panic!("no {path} in {:?}", paths(files)))
}

/// Every file list `fpkg new` can produce.
fn every_list(v: &Vars) -> Vec<(String, Vec<(String, String)>)> {
    let mut out = Vec::new();
    for minimal in [false, true] {
        for docker in [false, true] {
            out.push((
                format!("project minimal={minimal} docker={docker}"),
                gamemode_project_files(v, minimal, docker),
            ));
        }
        out.push((
            format!("package minimal={minimal}"),
            package_files(v, minimal, false),
        ));
        out.push((
            format!("standalone package minimal={minimal}"),
            package_files(v, minimal, true),
        ));
        out.push((
            format!("plugin minimal={minimal}"),
            plugin_files(v, minimal),
        ));
        out.push((format!("addon minimal={minimal}"), addon_files(v, minimal)));
    }
    out
}

#[test]
fn file_lists() {
    let v = vars("demo", "Demo");
    assert_eq!(
        paths(&gamemode_project_files(&v, false, false)),
        vec![
            "demo.txt",
            "packagespec.lua",
            "gamemode/init.lua",
            "gamemode/cl_init.lua",
            "demo.yml",
            ".gitignore",
            "config/.gitkeep",
            ".proofreader.yml",
            "README.md",
            "project/sh_project.lua",
            "project/cl_hooks.lua",
            "project/sv_hooks.lua",
            "project/factions/sh_citizen.lua",
            "project/languages/en.yml",
            "project/themes/cl_demo.lua",
        ]
    );
    let with_docker = gamemode_project_files(&v, false, true);
    assert_eq!(
        paths(&with_docker)[..15],
        paths(&gamemode_project_files(&v, false, false))[..]
    );
    assert_eq!(
        paths(&with_docker)[15..],
        ["Dockerfile", "docker-compose.yml", ".dockerignore"]
    );
    for docker in [false, true] {
        assert_eq!(
            paths(&gamemode_project_files(&v, true, docker)),
            vec![
                "demo.txt",
                "packagespec.lua",
                "gamemode/init.lua",
                "gamemode/cl_init.lua",
                "project/sh_project.lua"
            ]
        );
    }
    assert_eq!(
        paths(&package_files(&v, false, false)),
        vec!["packagespec.lua", "lib/sh_demo.lua"]
    );
    assert_eq!(
        paths(&package_files(&v, false, true)),
        vec![
            "packagespec.lua",
            "lib/sh_demo.lua",
            "README.md",
            ".gitignore"
        ]
    );
    assert_eq!(
        paths(&package_files(&v, true, false)),
        vec!["packagespec.lua", "lib/sh_demo.lua"]
    );
    assert_eq!(
        paths(&package_files(&v, true, true)),
        vec!["packagespec.lua", "lib/sh_demo.lua"]
    );
    assert_eq!(
        paths(&plugin_files(&v, false)),
        vec![
            "demo/plugin.yml",
            "demo/plugin/sh_plugin.lua",
            "demo/plugin/cl_hooks.lua",
            "demo/plugin/sv_hooks.lua",
            "demo/plugin/config/config.yml",
            "demo/plugin/languages/en.yml",
        ]
    );
    assert_eq!(paths(&plugin_files(&v, true)), vec!["sh_demo.lua"]);
    assert_eq!(
        paths(&addon_files(&v, false)),
        vec![
            "packagespec.lua",
            "addon.json",
            "lua/autorun/demo.lua",
            "lua/demo/sh_demo.lua",
            "lua/demo/cl_demo.lua",
            "lua/demo/sv_demo.lua",
            "README.md",
            ".gitignore",
        ]
    );
    assert_eq!(
        paths(&addon_files(&v, true)),
        vec!["packagespec.lua", "lua/autorun/demo.lua"]
    );
}

#[test]
fn every_placeholder_is_substituted() {
    for v in [vars("demo", "Demo"), tricky("my_cool_thing")] {
        for (what, files) in every_list(&v) {
            for (path, text) in &files {
                assert!(
                    !path.contains("{{") && !path.contains("}}"),
                    "{what}: {path}"
                );
                assert!(
                    !text.contains("{{") && !text.contains("}}"),
                    "{what}: {path}:\n{text}"
                );
                assert!(
                    (!text.is_empty() && text.ends_with('\n')) || path.ends_with("/.gitkeep"),
                    "{what}: {path}"
                );
            }
        }
    }
}

#[test]
fn names() {
    assert_eq!(pascal_case("my_plugin"), "MyPlugin");
    assert_eq!(pascal_case("a2_b_c3"), "A2BC3");
    assert_eq!(pascal_case("demo"), "Demo");
    assert_eq!(title_case("my_plugin"), "My Plugin");
    let v = vars("my_cool_plugin", "My Cool Plugin");
    assert!(
        file(
            &plugin_files(&v, false),
            "my_cool_plugin/plugin/sh_plugin.lua"
        )
        .contains("PLUGIN:set_global('MyCoolPlugin')\n")
    );
    assert!(
        file(
            &plugin_files(&v, false),
            "my_cool_plugin/plugin/sv_hooks.lua"
        )
        .contains("function MyCoolPlugin:PlayerInitialized(actor)\n")
    );
    assert!(
        file(&package_files(&v, false, false), "packagespec.lua")
            .contains("  s.global      = 'MyCoolPlugin'\n")
    );
    assert!(
        file(
            &package_files(&v, false, false),
            "lib/sh_my_cool_plugin.lua"
        )
        .contains("function MyCoolPlugin:register(id, value)\n")
    );
    assert!(
        file(
            &addon_files(&v, false),
            "lua/my_cool_plugin/sh_my_cool_plugin.lua"
        )
        .contains("MyCoolPlugin = MyCoolPlugin or {}\n")
    );
    assert!(
        file(&addon_files(&v, true), "lua/autorun/my_cool_plugin.lua")
            .contains("MyCoolPlugin = MyCoolPlugin or {}\n")
    );
    let project = gamemode_project_files(&v, false, true);
    assert!(
        file(&project, "project/sh_project.lua")
            .contains("PROJECT.default_theme = 'my_cool_plugin'\n")
    );
    assert!(
        file(&project, "project/themes/cl_my_cool_plugin.lua")
            .contains("THEME.id      = 'my_cool_plugin'\n")
    );
}

#[test]
fn render_is_one_pass() {
    let v = vars("demo", "{{id}} and {{global}}");
    assert_eq!(
        render("# {{title}} ({{id}})", &v),
        "# {{id}} and {{global}} (demo)"
    );
    assert_eq!(render("no placeholders", &v), "no placeholders");
}

#[test]
fn the_project_spec_is_the_one_new_wrote() {
    let files = gamemode_project_files(&vars("myproject", "My Project"), false, false);
    assert_eq!(
        file(&files, "packagespec.lua"),
        "Package:describe(function(s)\n  s.name        = 'My Project'\n  s.version     = '0.1.0'\n  s.date        = '2026-11-18'\n  s.summary     = ''\n  s.license     = 'MIT'\n\n  s.depends('flux', '~> 0.9')\n\n  -- Uncomment the dependency of the database driver the server uses, then run `fpkg install`.\n  -- SQLite needs none. MySQL and MariaDB use mysqloo, which is not an fpkg package yet:\n  -- copy its module to garrysmod/lua/bin by hand.\n  -- s.depends 'gmsv_pg'\nend)\n"
    );
    assert_eq!(
        file(&files, "myproject.txt"),
        "\"myproject\"\n{\n  \"title\"         \"My Project\"\n  \"base\"          \"sandbox\"\n  \"author\"        \"Jane Doe\"\n  \"description\"   \"\"\n  \"version\"       \"0.1.0\"\n  \"menusystem\"    \"1\"\n}\n"
    );
    let yml = file(&files, "myproject.yml");
    assert_eq!(
        yml,
        GAMEMODE_PROJECT
            .iter()
            .find(|(p, _)| *p == "{{id}}.yml")
            .unwrap()
            .1
    );
    assert!(
        yml.starts_with(
            "# The plugins of Flux that the project loads, and the config values it sets.\n"
        ),
        "{yml}"
    );
    for part in [
        "\nprofile: roleplay\n",
        "\n# depends:\n#   - items\n#   - doors\n#   - levels\n",
        "\n# exclude:\n#   - auto_walk\n#   - third_person\n",
        "\ndepends_development:\n  - dev_hud\n  - profiler\n",
        "\ncharacters_limit: 3\nchatbox_max_message_length: 256\n# raise_gun_sprint_lowers_weapon: true\n",
    ] {
        assert!(yml.contains(part), "{part:?} not in\n{yml}");
    }
    assert!(yml.lines().all(|l| l.len() <= 100), "{yml}");
    assert_eq!(
        file(&files, ".gitignore"),
        "/packages/*\n/db/\n/config/*\n!/config/.gitkeep\n*.local.yml\n*.local.lua\n/content/resource/fonts/fa-*.ttf\n/target/\n/.fpkg/garrysmod/\n"
    );
    assert_eq!(file(&files, "config/.gitkeep"), "");
    assert_eq!(
        file(
            &gamemode_project_files(&vars("myproject", "My Project"), true, true),
            "packagespec.lua"
        ),
        file(&files, "packagespec.lua")
    );
}

#[test]
fn standalone_packages_declare_their_id() {
    for minimal in [false, true] {
        let v = vars("solo", "Solo");
        assert!(
            file(&package_files(&v, minimal, true), "packagespec.lua").starts_with(
                "Package:describe(function(s)\n  s.id          = 'solo'\n  s.name        = 'Solo'\n"
            )
        );
        assert!(!file(&package_files(&v, minimal, false), "packagespec.lua").contains("s.id"));
        assert!(
            file(&addon_files(&v, minimal), "packagespec.lua")
                .starts_with("Package:describe(function(s)\n  s.id          = 'solo'\n")
        );
    }
}

/// Compiles every Lua file with the VM of the game (GLua syntax included).
#[test]
fn lua_compiles() {
    let lua = nl::new().unwrap();
    for v in [vars("demo", "Demo"), tricky("my_cool_thing")] {
        for (what, files) in every_list(&v) {
            for (path, text) in files.iter().filter(|(p, _)| p.ends_with(".lua")) {
                if let Err(e) = lua
                    .load(text.as_str())
                    .set_name(path.as_str())
                    .into_function()
                {
                    panic!("{what}: {path} does not compile: {e}\n{text}");
                }
            }
        }
    }
}

/// The specs evaluate, and give back the title and the author as they were.
#[test]
fn specs_evaluate_to_the_inputs() {
    let v = tricky("my_cool_thing");
    let tmp = tempfile::tempdir().unwrap();
    for (what, files) in every_list(&v) {
        let Some((_, spec)) = files.iter().find(|(p, _)| p == SPEC_FILE) else {
            continue;
        };
        let dir = tmp.path().join(what.replace([' ', '='], "_")).join(&v.id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(SPEC_FILE), spec).unwrap();
        let loc = SpecLocation {
            project_root: dir.clone(),
            dir: dir.clone(),
            id: v.id.clone(),
            project_id: v.id.clone(),
            is_project_manifest: true,
            lua_path: format!("{}/", v.id),
        };
        let m = spec::load_here(&loc, Env::Production, &loc.spec_path())
            .unwrap_or_else(|e| panic!("{what}: {e}\n{spec}"));
        assert_eq!(m.name, v.title, "{what}");
        if spec.contains("s.authors") {
            assert_eq!(m.authors, vec![v.author.clone()], "{what}");
        }
        if what.starts_with("project") {
            assert_eq!(
                m.dependencies[0].constraint.to_string(),
                ">= 0.9.1",
                "{what}"
            );
        }
    }
}

/// A KeyValues string runs from quote to quote: the values hold no `"`.
#[test]
fn keyvalues_are_valid() {
    let v = tricky("my_cool_thing");
    let txt = file(
        &gamemode_project_files(&v, false, true),
        "my_cool_thing.txt",
    )
    .to_string();
    for line in txt.lines().filter(|l| l.contains('"')) {
        let quotes = line.matches('"').count();
        assert!(quotes == 2 || quotes == 4, "{line}");
    }
    assert!(
        txt.contains("  \"title\"         \"O'Neil's 'Big': RP\"\n"),
        "{txt}"
    );
    assert!(
        txt.contains("  \"author\"        \"Jo 'JD' O'Hara: Dev\"\n"),
        "{txt}"
    );
}

/// The text that a YAML scalar on one line stands for when YAML 1.1 reads it as
/// a string: single-quoted with `''` for `'`, double-quoted with libyaml's
/// escapes, or plain when `plain_is_text` holds. `None` for a scalar of
/// another type, one that is not valid, and one that holds a character that
/// has to be escaped.
fn yaml_value(s: &str) -> Option<String> {
    if s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{FEFF}' | '\u{FFFE}' | '\u{FFFF}'
            )
    }) {
        return None;
    }
    if let Some(inner) = s.strip_prefix('\'') {
        let inner = inner.strip_suffix('\'')?;
        if inner.replace("''", "").contains('\'') {
            return None;
        }
        return Some(inner.replace("''", "'"));
    }
    if let Some(inner) = s.strip_prefix('"') {
        return unescape_yaml(inner.strip_suffix('"')?);
    }
    plain_is_text(s).then(|| s.to_string())
}

/// The inside of a double-quoted YAML scalar with its escapes read; `None` for
/// a `"` that is not escaped and an escape that libyaml does not know.
fn unescape_yaml(inner: &str) -> Option<String> {
    let mut out = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return None,
            '\\' => {}
            c => {
                out.push(c);
                continue;
            }
        }
        let e = chars.next()?;
        let digits = match e {
            'x' => 2,
            'u' => 4,
            'U' => 8,
            _ => 0,
        };
        if digits > 0 {
            let hex: String = chars.by_ref().take(digits).collect();
            if hex.len() != digits || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            continue;
        }
        out.push(match e {
            '0' => '\0',
            'a' => '\u{7}',
            'b' => '\u{8}',
            't' | '\t' => '\t',
            'n' => '\n',
            'v' => '\u{b}',
            'f' => '\u{c}',
            'r' => '\r',
            'e' => '\u{1b}',
            ' ' => ' ',
            '"' => '"',
            '/' => '/',
            '\\' => '\\',
            'N' => '\u{85}',
            '_' => '\u{a0}',
            'L' => '\u{2028}',
            'P' => '\u{2029}',
            _ => return None,
        });
    }
    Some(out)
}

/// Whether a plain scalar in block style is valid and reads as its own text in
/// YAML 1.1, in Flux as in the other readers: it does not start with an
/// indicator or a space, holds neither `: ` nor ` #`, ends with neither `:`
/// nor a space, is not null, a boolean (`y` and `n` too, in any letter case,
/// with `ſ` for `s` and `ﬀ` for `ff`), a merge key, a value key, a symbol or a
/// special float, and is not made of nothing but the characters of numbers and
/// timestamps when it starts with a digit.
fn plain_is_text(s: &str) -> bool {
    let Some(first) = s.chars().next() else {
        return false;
    };
    let word = s.replace('ſ', "s").replace('ﬀ', "ff").to_lowercase();
    let numeric = |c: char| c.is_ascii_hexdigit() || "oOtTxXzZ_,.:+- ".contains(c);
    !first.is_whitespace()
        && !"-?:,[]{}#&*!|>'\"%@`~+.<=".contains(first)
        && !s.ends_with(char::is_whitespace)
        && !s.ends_with(':')
        && !s.contains(": ")
        && !s.contains(" #")
        && !["null", "yes", "true", "on", "no", "false", "off", "y", "n"].contains(&word.as_str())
        && !(first.is_ascii_digit() && s.chars().all(numeric))
}

/// Text that YAML reads as something else, or cannot hold, unless it is quoted.
const YAML_TRICKY: &[&str] = &[
    "",
    "Yes",
    "123",
    "- item",
    "a: b #c",
    "12:30",
    "2026-12-08",
    "~",
    "Back\\slash \"quoted\"",
    "All ' \" \\ : #",
    "\"Quoted\"",
    "'Single'",
    " spaced ",
    "Tab\there",
    "Two\nlines",
    "Ünïcödé",
    "\u{2028}",
];

/// The parts of the templates that hold a placeholder read back as the text
/// of the placeholder: a `_yaml` placeholder as its value, and a plain one as
/// text that YAML does not read as anything else, for ids that YAML would read
/// as booleans or null unquoted, and for titles and authors that YAML would
/// read as something else or cannot hold.
#[test]
fn yaml_placeholders_read_back_as_their_text() {
    let ids = ["demo", "yes", "on", "off", "null", "true", "no", "y", "n"];
    let templates: Vec<&Template> = GAMEMODE_PROJECT
        .iter()
        .chain(PLUGIN)
        .filter(|(p, _)| {
            p.ends_with(".yml") && *p != ".proofreader.yml" && *p != "docker-compose.yml"
        })
        .collect();
    assert_eq!(templates.len(), 5);
    let mut checked = 0;
    for (i, id) in ids.iter().enumerate() {
        for (j, title) in YAML_TRICKY.iter().enumerate() {
            let v = Vars {
                author: YAML_TRICKY[(i + j) % YAML_TRICKY.len()].into(),
                ..vars(id, title)
            };
            for (path, text) in &templates {
                for line in text
                    .lines()
                    .map(str::trim_start)
                    .filter(|l| l.contains("{{") && !l.starts_with('#'))
                {
                    let parts = match line.split_once(": ") {
                        Some((key, value)) => vec![key, value],
                        None => vec![line.strip_suffix(':').unwrap_or(line)],
                    };
                    for part in parts {
                        let expected = render(&part.replace("_yaml}}", "}}"), &v);
                        let written = render(part, &v);
                        assert_eq!(
                            yaml_value(&written).as_deref(),
                            Some(expected.as_str()),
                            "{path}: {line} with {v:?} is {written}"
                        );
                        checked += 1;
                    }
                }
            }
        }
    }
    assert!(checked > 1000, "{checked}");
    let plugin = plugin_files(&tricky("p"), false);
    assert_eq!(
        file(&plugin, "p/plugin.yml"),
        "name: 'O''Neil''s \"Big\": RP'\ndescription: \"Greets players once their game has loaded.\"\nauthor: 'Jo \"JD\" O''Hara: Dev'\nversion: 0.1.0\n"
    );
    let plugin = plugin_files(&vars("yes", "Yes Plugin"), false);
    assert!(
        file(&plugin, "yes/plugin.yml").starts_with("name: Yes Plugin\n"),
        "{}",
        file(&plugin, "yes/plugin.yml")
    );
    let config = file(&plugin, "yes/plugin/config/config.yml");
    assert!(
        config.starts_with("categories:\n  'yes':\n    name: config.yes.title\n")
            && config.contains("\n  yes_greeting:\n")
            && config.contains("\n    category: 'yes'\n"),
        "{config}"
    );
    let en = file(&plugin, "yes/plugin/languages/en.yml");
    assert!(
        en.contains("\n  config:\n    'yes':\n      title: Yes Plugin\n")
            && en.contains("\n  notification:\n    'yes':\n"),
        "{en}"
    );
    let project = gamemode_project_files(&vars("y", "Y"), false, false);
    assert!(
        file(&project, "project/languages/en.yml").contains("\nen:\n  \"y\":\n"),
        "{}",
        file(&project, "project/languages/en.yml")
    );
    let project = gamemode_project_files(&vars("true", "True"), false, true);
    assert!(
        file(&project, "docker-compose.yml").contains("\n    image: 'true'\n"),
        "{}",
        file(&project, "docker-compose.yml")
    );
}

/// What `yaml_str` writes, by the rule that decides it. Each of these reads
/// back as its text in libyaml's bindings and in Flux's reader.
#[test]
fn yaml_scalars() {
    for (text, scalar) in [
        ("Demo", "Demo"),
        ("My Cool RP", "My Cool RP"),
        ("a  b", "a  b"),
        ("_private", "_private"),
        ("O'Neil", "O'Neil"),
        ("say \"hi\"", "say \"hi\""),
        ("back\\slash", "back\\slash"),
        ("C:\\games", "C:\\games"),
        ("a:b", "a:b"),
        ("C# RP", "C# RP"),
        ("http://x.org/a#b", "http://x.org/a#b"),
        ("a, [b] {c}", "a, [b] {c}"),
        ("Ünïcödé", "Ünïcödé"),
        ("Привет", "Привет"),
        ("日本語", "日本語"),
        ("Ⅻ", "Ⅻ"),
        ("yess", "yess"),
        ("Yes!", "Yes!"),
        ("2Fort", "2Fort"),
        ("1st Squad", "1st Squad"),
        ("10%", "10%"),
        ("12:30 PM", "12:30 PM"),
        ("0xG", "0xG"),
        ("", "''"),
        ("yes", "'yes'"),
        ("Yes", "'Yes'"),
        ("NO", "'NO'"),
        ("on", "'on'"),
        ("Off", "'Off'"),
        ("true", "'true'"),
        ("False", "'False'"),
        ("null", "'null'"),
        ("NULL", "'NULL'"),
        ("yeſ", "'yeſ'"),
        ("oﬀ", "'oﬀ'"),
        ("123", "'123'"),
        ("0", "'0'"),
        ("1,000", "'1,000'"),
        ("1_000", "'1_000'"),
        ("0x1F", "'0x1F'"),
        ("0b101", "'0b101'"),
        ("0o17", "'0o17'"),
        ("017", "'017'"),
        ("0189", "'0189'"),
        ("1.5", "'1.5'"),
        ("1.", "'1.'"),
        ("1.0e+3", "'1.0e+3'"),
        ("1e3", "'1e3'"),
        ("1.0.0", "'1.0.0'"),
        ("3D", "'3D'"),
        ("12:30", "'12:30'"),
        ("1:30:00.5", "'1:30:00.5'"),
        ("2026-12-08", "'2026-12-08'"),
        ("2026-12-08 10:20:30 +02:00", "'2026-12-08 10:20:30 +02:00'"),
        ("2026-12-08T10:20:30.5Z", "'2026-12-08T10:20:30.5Z'"),
        ("trail ", "'trail '"),
        ("a: b", "'a: b'"),
        ("ends:", "'ends:'"),
        ("a #b", "'a #b'"),
        ("x\u{a0}", "'x\u{a0}'"),
        ("\"double\"", "'\"double\"'"),
        ("\"a\" b", "'\"a\" b'"),
        ("O'Neil's \"Big\": RP", "'O''Neil''s \"Big\": RP'"),
        ("1: \"x\"", "'1: \"x\"'"),
        ("y", "\"y\""),
        ("Y", "\"Y\""),
        ("n", "\"n\""),
        ("N", "\"N\""),
        ("~", "\"~\""),
        (".inf", "\".inf\""),
        ("-.inf", "\"-.inf\""),
        (".NaN", "\".NaN\""),
        ("+7", "\"+7\""),
        ("-1", "\"-1\""),
        (":sym", "\":sym\""),
        (":\"sym\"", "':\"sym\"'"),
        ("<<", "\"<<\""),
        ("=", "\"=\""),
        (" lead", "\" lead\""),
        ("#tag", "\"#tag\""),
        ("- item", "\"- item\""),
        ("-x", "\"-x\""),
        ("---", "\"---\""),
        ("[a]", "\"[a]\""),
        ("{a}", "\"{a}\""),
        ("&anchor", "\"&anchor\""),
        ("*alias", "\"*alias\""),
        ("!tag", "\"!tag\""),
        ("|", "\"|\""),
        (">", "\">\""),
        ("%YAML", "\"%YAML\""),
        ("@at", "\"@at\""),
        ("`tick", "\"`tick\""),
        ("?", "\"?\""),
        (",", "\",\""),
        ("'single'", "\"'single'\""),
        ("\\back", "\"\\\\back\""),
        ("\"", "\"\\\"\""),
        ("😀 RP", "\"😀 RP\""),
        ("\u{a0}x", "\"\u{a0}x\""),
        ("\u{301}a", "\"\u{301}a\""),
        ("a\tb", "\"a\\tb\""),
        ("Two\nlines", "\"Two\\nlines\""),
        ("trailing\n", "\"trailing\\n\""),
        ("\r", "\"\\r\""),
        ("a\u{85}b", "\"a\\Nb\""),
        ("a\u{2028}b", "\"a\\Lb\""),
        ("a\u{2029}b", "\"a\\Pb\""),
        ("\u{feff}bom", "\"\\uFEFFbom\""),
        ("\0", "\"\\0\""),
        ("\u{7}\u{8}\u{b}\u{c}\u{1b}", "\"\\a\\b\\v\\f\\e\""),
        ("\u{1}", "\"\\x01\""),
        ("\u{7f}", "\"\\x7F\""),
        ("\u{9f}", "\"\\x9F\""),
        ("\u{fffe}\u{ffff}", "\"\\uFFFE\\uFFFF\""),
        ("O'Neil \"x\"\t\\", "\"O'Neil \\\"x\\\"\\t\\\\\""),
    ] {
        assert_eq!(yaml_str(text), scalar, "{text:?}");
        assert_eq!(yaml_value(scalar).as_deref(), Some(text), "{scalar}");
    }
}

/// Every text, of pieces that YAML reads in a special way put together, is
/// written on one line as a scalar that reads back as it.
#[test]
fn yaml_str_reads_back() {
    const CHARS: &str = "aZ019 :#'\"\\-.,[}&*!|>%@`?~+_=exTyN\t\n\r\u{85}\u{2028}\u{2029}\u{feff}\u{a0}éſﬀ😀\0\u{1b}\u{7f}\u{9f}\u{fffe}\u{ffff}";
    const WORDS: &[&str] = &[
        "  ",
        "<<",
        "yes",
        "Off",
        "null",
        "true",
        ".inf",
        "0x",
        "1,0",
        "1.0e+3",
        "12:30",
        "2026-12-08",
    ];
    let pieces: Vec<String> = CHARS
        .chars()
        .map(String::from)
        .chain(WORDS.iter().map(|w| w.to_string()))
        .collect();
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % n as u64).unwrap()
    };
    for _ in 0..50_000 {
        let text: String = (0..=next(4))
            .map(|_| pieces[next(pieces.len())].as_str())
            .collect();
        let scalar = yaml_str(&text);
        assert_eq!(
            yaml_value(&scalar).as_deref(),
            Some(text.as_str()),
            "{text:?}"
        );
        assert!(!scalar.contains(['\n', '\r', '\t']), "{text:?}: {scalar}");
    }
    for c in (0..=0x10_FFFF).filter_map(char::from_u32) {
        let text = c.to_string();
        assert_eq!(
            yaml_value(&yaml_str(&text)).as_deref(),
            Some(text.as_str()),
            "{c:?}"
        );
    }
}

#[test]
fn addon_json_is_valid() {
    let v = tricky("my_addon");
    let json: serde_json::Value =
        serde_json::from_str(file(&addon_files(&v, false), "addon.json")).unwrap();
    assert_eq!(json["title"], v.title);
    assert_eq!(json["type"], "ServerContent");
    assert_eq!(json["tags"], serde_json::json!([]));
    assert_eq!(
        json["ignore"],
        serde_json::json!(["packagespec.lua", "README.md", ".git*", ".fpkgignore"])
    );
}

#[test]
fn gitignore_of_a_project() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let gi = root.join(".gitignore");
    assert_eq!(gitignore_packages(root, "x").unwrap(), Gitignore::Untouched);
    assert!(!gi.exists());
    std::fs::write(&gi, "/packages/*\n/db/").unwrap();
    assert_eq!(gitignore_packages(root, "x").unwrap(), Gitignore::Appended);
    assert_eq!(
        std::fs::read_to_string(&gi).unwrap(),
        "/packages/*\n/db/\n!/packages/x/\n"
    );
    assert_eq!(gitignore_packages(root, "x").unwrap(), Gitignore::Untouched);
    assert_eq!(gitignore_packages(root, "y").unwrap(), Gitignore::Appended);
    assert_eq!(
        std::fs::read_to_string(&gi).unwrap(),
        "/packages/*\n/db/\n!/packages/x/\n!/packages/y/\n"
    );
    for line in ["/packages/", "packages/"] {
        std::fs::write(&gi, format!("{line}\n")).unwrap();
        assert_eq!(
            gitignore_packages(root, "x").unwrap(),
            Gitignore::Ignored(line.to_string())
        );
        assert_eq!(std::fs::read_to_string(&gi).unwrap(), format!("{line}\n"));
    }
    std::fs::write(&gi, "/db/\n").unwrap();
    assert_eq!(gitignore_packages(root, "x").unwrap(), Gitignore::Untouched);
}

#[test]
fn docker_matrix() {
    let v = vars("my_rp", "My RP");
    let with = gamemode_project_files(&v, false, true);
    let without = gamemode_project_files(&v, false, false);
    let readme = file(&with, "README.md");
    let section = render(
        README_DOCKER,
        &Vars {
            docker: true,
            ..v.clone()
        },
    );
    assert!(
        section.starts_with("## Running it with Docker\n") && section.ends_with("\n\n"),
        "{section}"
    );
    assert!(!section.contains("{{"));
    assert_eq!(
        readme.replacen(&section, "", 1),
        file(&without, "README.md")
    );
    assert!(
        readme.contains("\n\n## Running it with Docker\n")
            && readme.contains("\n\n## Running it on a server without Docker\n"),
        "{readme}"
    );
    assert!(!file(&without, "README.md").contains("Docker\n\nYou need Docker"));
    assert!(file(&without, "README.md").contains(
        "A gamemode project for the Flux framework.\n\n## Running it on a server without Docker\n"
    ));
    assert_eq!(
        file(&with, ".gitignore"),
        format!(
            "{}/docker-compose.override.yml\n",
            file(&without, ".gitignore")
        )
    );
    for name in ["Dockerfile", "docker-compose.yml", ".dockerignore"] {
        assert!(!paths(&without).contains(&name), "{name}");
    }
    let dockerfile = file(&with, "Dockerfile");
    assert!(
        dockerfile.contains("COPY --chown=steam:steam . garrysmod/gamemodes/my_rp\n"),
        "{dockerfile}"
    );
    assert!(
        dockerfile.contains(
            "ENTRYPOINT [\"./srcds_run_x64\", \"-norestart\", \"+gamemode\", \"my_rp\"]\n"
        ),
        "{dockerfile}"
    );
    let compose = file(&with, "docker-compose.yml");
    assert!(
        compose.contains("    image: my_rp\n")
            && compose.contains("      - .:/home/steam/flux_server/garrysmod/gamemodes/my_rp\n"),
        "{compose}"
    );
    assert!(!compose.contains("/home/luna") && !dockerfile.contains("/home/luna"));
    assert!(readme.contains("docker build -t my_rp ."), "{readme}");
    for minimal in [false, true] {
        for docker in [false, true] {
            let files = gamemode_project_files(&v, minimal, docker);
            assert_eq!(
                paths(&files).contains(&"Dockerfile"),
                docker && !minimal,
                "minimal={minimal} docker={docker}"
            );
        }
    }
}

/// The instructions that come before the copy of the project are those of the
/// development image of Flux, so the two share their layers.
#[test]
fn dockerfile_shares_the_server_layers() {
    let dockerfile = file(
        &gamemode_project_files(&vars("demo", "Demo"), false, true),
        "Dockerfile",
    )
    .to_string();
    let instructions: Vec<&str> = dockerfile
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .collect();
    let end = instructions
        .iter()
        .position(|l| l.starts_with("COPY --from=lua_shared"))
        .unwrap();
    assert_eq!(instructions[0], "ARG LUA_SHARED=flux");
    assert_eq!(instructions[1], "FROM scratch AS deps");
    assert_eq!(
        instructions[end],
        "COPY --from=lua_shared --chown=steam:steam --chmod=755 /lua_shared/ bin/linux64/"
    );
    assert!(instructions.contains(&"FROM steamcmd/steamcmd:debian-trixie"));
    assert!(
        instructions.contains(&"ARG LUA_SHARED_URL=https://data.nighty.cloud/gmod/lua_shared.so")
    );
}
