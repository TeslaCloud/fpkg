//! Reading the log of the server: its lines without escape sequences, the lines that say
//! how the boot went, and the Lua errors and lua_shared warnings in it.

use serde_json::json;

/// The line Flux prints once it has booted.
pub const BOOT_LINE: &str = "Boot complete in";
/// The start of the line the entry point of the image prints before it starts the server.
const START_LINE: &str = "Starting the \"";
/// How many lines of the log `Boot::render` shows when the server did not boot.
const TAIL: usize = 30;

/// The background Flux's `ErrorNoHalt` prints its text on, and the reset that ends it.
const RED_OPEN: &str = "\x1b[41;15m";
const RED_CLOSE: &str = "\x1b[0m";

/// `text` without its control sequences (`ESC [ <digits ; ?> <letter>`) and character set
/// selections (`ESC ( x`, `ESC ) x`). Any other escape stays.
pub fn plain(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut kept = 0;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != 0x1b {
            i += 1;
            continue;
        }
        let end = match bytes.get(i + 1) {
            Some(b'[') => {
                let mut j = i + 2;
                while j < bytes.len()
                    && (bytes[j].is_ascii_digit() || matches!(bytes[j], b';' | b'?'))
                {
                    j += 1;
                }
                (j < bytes.len() && bytes[j].is_ascii_alphabetic()).then_some(j + 1)
            }
            Some(b'(' | b')') => bytes
                .get(i + 2)
                .is_some_and(u8::is_ascii_alphanumeric)
                .then_some(i + 3),
            _ => None,
        };
        match end {
            Some(end) => {
                out.push_str(&text[kept..i]);
                kept = end;
                i = end;
            }
            None => i += 1,
        }
    }
    out.push_str(&text[kept..]);
    out
}

/// The lines of `text`, which may end in `\r\n`, `\r` or `\n`.
pub fn lines_of(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(['\r', '\n']) {
        lines.push(&rest[..at]);
        let skip = if rest[at..].starts_with("\r\n") { 2 } else { 1 };
        rest = &rest[at + skip..];
    }
    lines.push(rest);
    lines
}

/// Whether `c` is blank: Unicode white space and the ASCII separators `\x1c` to `\x1f`.
fn blank(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

pub fn trim(s: &str) -> &str {
    s.trim_matches(blank)
}

pub fn trim_end(s: &str) -> &str {
    s.trim_end_matches(blank)
}

/// A line of a Lua stack: blanks, then `<n>.` or `from`, then a space.
fn is_stack_line(line: &str) -> bool {
    let rest = line.trim_start_matches(blank);
    if rest.len() == line.len() {
        return false;
    }
    if rest.starts_with("from ") {
        return true;
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    digits > 0 && rest[digits..].starts_with(". ")
}

/// A warning of lua_shared or of the NL compiler: `lua_shared: ...` or `NL: ...` (after an
/// optional `#`), or `<file>:<line>:<column>: warning: ...`.
fn is_warning(line: &str) -> bool {
    let tagged = line.strip_prefix('#').unwrap_or(line);
    if tagged.starts_with("lua_shared: ") || tagged.starts_with("NL: ") {
        return true;
    }
    let Some(space) = line.find(blank) else {
        return false;
    };
    if !line[space..].starts_with(" warning: ") {
        return false;
    }
    let Some(position) = line[..space].strip_suffix(':') else {
        return false;
    };
    let number = |s: &str| -> Option<usize> {
        let digits = s.bytes().rev().take_while(u8::is_ascii_digit).count();
        (digits > 0 && s[..s.len() - digits].ends_with(':')).then(|| s.len() - digits - 1)
    };
    let Some(column) = number(position) else {
        return false;
    };
    let Some(file) = number(&position[..column]) else {
        return false;
    };
    file > 0
}

/// What lua_shared prints that is not a warning: the environment it runs in, and the
/// notice of a changed gamemode file.
fn is_notice(line: &str) -> bool {
    let tagged = line.strip_prefix('#').unwrap_or(line);
    tagged.starts_with("lua_shared: development (")
        || tagged.starts_with("lua_shared: production (")
        || tagged.starts_with("lua_shared: a changed gamemode file runs again")
}

/// What an entry of the log is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// An `[ERROR]` block with its stack.
    Error,
    /// Text that Flux's `ErrorNoHalt` printed on a red background, with the stack after it.
    Red,
    /// A warning of lua_shared or of the NL compiler.
    Warning,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Error => "error",
            Kind::Red => "red",
            Kind::Warning => "warning",
        }
    }
}

/// A Lua error or warning, with the number of times the log has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub kind: Kind,
    pub text: String,
    pub count: usize,
}

/// The Lua errors and lua_shared warnings of a log, in the order they first appear. Each
/// distinct one is listed once, with the times it repeats.
pub fn scan(text: &str) -> Vec<Entry> {
    struct Scanner {
        entries: Vec<Entry>,
        current: Option<(Kind, Vec<String>)>,
    }

    impl Scanner {
        fn flush(&mut self) {
            let Some((kind, mut lines)) = self.current.take() else {
                return;
            };
            if lines.is_empty() {
                return;
            }
            while lines.last().is_some_and(|l| trim(l).is_empty()) {
                lines.pop();
            }
            let text = lines.join("\n");
            match self
                .entries
                .iter_mut()
                .find(|e| e.kind == kind && e.text == text)
            {
                Some(e) => e.count += 1,
                None => self.entries.push(Entry {
                    kind,
                    text,
                    count: 1,
                }),
            }
        }

        fn kind(&self) -> Option<Kind> {
            self.current.as_ref().map(|(k, _)| *k)
        }

        fn push(&mut self, line: String) {
            if let Some((_, lines)) = &mut self.current {
                lines.push(line);
            }
        }
    }

    let mut s = Scanner {
        entries: Vec::new(),
        current: None,
    };
    let mut in_red = false;
    for raw in lines_of(text) {
        let opens = raw.rfind(RED_OPEN);
        let closes = raw.rfind(RED_CLOSE);
        let line = trim_end(&plain(raw)).to_string();
        if in_red || opens.is_some() {
            if s.kind() == Some(Kind::Error) && opens.is_some() && !in_red {
                s.flush();
            }
            if s.current.is_none() {
                s.current = Some((Kind::Red, Vec::new()));
            }
            let started = s.current.as_ref().is_some_and(|(_, l)| !l.is_empty());
            if !trim(&line).is_empty() || started {
                s.push(line);
            }
            if opens.is_some() || closes.is_some() {
                in_red = opens.map_or(-1, |o| o as i64) > closes.map_or(-1, |c| c as i64);
            }
            continue;
        }
        if line.starts_with("[ERROR]") {
            s.flush();
            s.current = Some((Kind::Error, vec![line]));
        } else if is_warning(&line) && !is_notice(&line) {
            s.flush();
            s.current = Some((Kind::Warning, vec![line]));
            s.flush();
        } else if s.current.is_some() && is_stack_line(&line) {
            s.push(line);
        } else if s.current.is_some() && trim(&line).is_empty() {
            s.push(String::new());
        } else {
            s.flush();
        }
    }
    s.flush();
    s.entries
}

/// The Lua errors and lua_shared warnings of a log.
pub struct Report {
    pub entries: Vec<Entry>,
}

impl Report {
    pub fn of(text: &str) -> Report {
        Report {
            entries: scan(text),
        }
    }

    pub fn errors(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.kind != Kind::Warning)
            .count()
    }

    pub fn warnings(&self) -> usize {
        self.entries.len() - self.errors()
    }

    pub fn is_clean(&self) -> bool {
        self.entries.is_empty()
    }

    /// The report as it is printed: a summary line, then each entry after a blank line,
    /// with `(<n> times)` under one that repeats.
    pub fn render(&self) -> String {
        if self.entries.is_empty() {
            return "No Lua errors or lua_shared warnings.\n".into();
        }
        let mut out = format!(
            "{} Lua error(s), {} lua_shared warning(s):\n",
            self.errors(),
            self.warnings()
        );
        for e in &self.entries {
            out.push('\n');
            out.push_str(&e.text);
            out.push('\n');
            if e.count > 1 {
                out.push_str(&format!("({} times)\n", e.count));
            }
        }
        out
    }

    pub fn json(&self) -> serde_json::Value {
        let entries: Vec<_> = self
            .entries
            .iter()
            .map(|e| json!({ "kind": e.kind.as_str(), "text": e.text, "count": e.count }))
            .collect();
        json!({ "errors": self.errors(), "warnings": self.warnings(), "entries": entries })
    }
}

/// How the boot went, read from the log of the server since it started.
pub struct Boot {
    /// The line in which the entry point names the project, its environment and database.
    pub start: Option<String>,
    /// The line Flux prints once it has booted.
    pub boot: Option<String>,
    /// Why the server did not boot, when it did not.
    pub reason: Option<String>,
    /// The last lines of the log that are not blank, when the server did not boot.
    pub tail: Vec<String>,
}

impl Boot {
    /// `reason` is what to say when the log has no boot line.
    pub fn of(text: &str, reason: impl FnOnce() -> String) -> Boot {
        let clean: Vec<String> = lines_of(text)
            .into_iter()
            .map(|l| trim(&plain(l)).to_string())
            .collect();
        let start = clean.iter().find(|l| l.starts_with(START_LINE)).cloned();
        let boot = clean.iter().find(|l| l.starts_with(BOOT_LINE)).cloned();
        let (reason, tail) = if boot.is_some() {
            (None, Vec::new())
        } else {
            let lines: Vec<String> = clean.into_iter().filter(|l| !l.is_empty()).collect();
            let from = lines.len().saturating_sub(TAIL);
            (Some(reason()), lines[from..].to_vec())
        };
        Boot {
            start,
            boot,
            reason,
            tail,
        }
    }

    pub fn booted(&self) -> bool {
        self.boot.is_some()
    }

    /// The start line and the boot line, or why it did not boot and the last lines of the
    /// log, then a blank line.
    pub fn render(&self) -> String {
        let mut out = String::new();
        if let Some(start) = &self.start {
            out.push_str(start);
            out.push('\n');
        }
        match &self.boot {
            Some(boot) => {
                out.push_str(boot);
                out.push('\n');
            }
            None => {
                out.push_str(&format!(
                    "Flux did not boot: {}. The last lines of the log:\n",
                    self.reason.as_deref().unwrap_or("unknown")
                ));
                out.push_str(&self.tail.join("\n"));
                out.push('\n');
            }
        }
        out.push('\n');
        out
    }

    pub fn json(&self) -> serde_json::Value {
        json!({
            "booted": self.booted(),
            "start": self.start,
            "boot": self.boot,
            "reason": self.reason,
            "tail": self.tail,
        })
    }
}
