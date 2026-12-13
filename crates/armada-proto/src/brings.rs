//! What an agent's own folder's settings bring that runs as the account, as its start read
//! them before its harness ran (ARMADA-HOST-21): its start's line. Read, never run or
//! expanded; each name cut and cleaned as the daemon read it; never an argument, a value, a
//! URL's path or a file's contents. With no sandbox an agent can write its folder's
//! settings itself: the line says what a folder brought at the start, and is no boundary.

use serde::{Deserialize, Serialize};

/// How many of one kind are named before "and N more".
pub const BRINGS_NAMED: usize = 5;

/// What a start found its agent's own folder's settings bring (and Codex's, the account's
/// own hooks and plugins): kept with the run ([`crate::StartedWith::brings`]).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderBrings {
    /// What they run, start or change, in the order read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<Brought>,
    /// Their files that couldn't be read, and why: the start went on without them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unread: Vec<Unread>,
    /// A hash of all of the folder's own that was read, each entry whole (its command and
    /// values too, of which nothing else is kept): a start whose hash differs from its last
    /// start's is told again, whatever is shown. Empty where they bring nothing.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub hash: String,
    /// The same of the account's own (Codex's hooks and plugins in its home), told once for
    /// the host, not an agent.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub account_hash: String,
}

/// One thing a folder's (or the account's) settings bring.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Brought {
    pub kind: BroughtKind,
    #[serde(default, skip_serializing_if = "Whose::is_folder")]
    pub whose: Whose,
    /// What is shown of it: a program's first word (or "a command"), a host, a server's,
    /// plugin's or variable's name, a path; empty where it is counted.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    /// A server's program or host; a hook's event; a helper's setting.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// The file it is in, from the agent's folder (`.claude/settings.json`) or the account's
    /// home (`~/.codex/config.toml`).
    pub file: String,
    /// How many, where it is counted rather than named (commands allowed, folders, rules
    /// files).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub count: u32,
    /// Its start held it off: Claude Code's `.mcp.json` servers and Codex's plugins, with the
    /// account's connectors off.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_off: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

/// What a [`Brought`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BroughtKind {
    /// A hook's command: its program.
    Hook,
    /// A hook sent to a URL: its host.
    HookUrl,
    /// A command a setting runs of itself (`statusLine`, `apiKeyHelper`): its program.
    Helper,
    /// An MCP server its harness starts (Codex's `mcp_servers` in a trusted folder).
    McpServer,
    /// An MCP server a folder's `.mcp.json` names (Claude Code: started where its settings
    /// allow it, or held off with the account's connectors).
    McpNamed,
    /// A plugin turned on.
    Plugin,
    /// A plugin marketplace added.
    Marketplace,
    /// An environment variable set for it, or (Codex's) for its commands.
    Env,
    /// An environment variable that changes where it signs in or sends its requests
    /// (`ANTHROPIC_BASE_URL`): said apart.
    ProviderEnv,
    /// Commands allowed without asking (`permissions.allow`): counted.
    Allow,
    /// Its permission checks bypassed (`permissions.defaultMode`).
    Bypass,
    /// More folders given it (`additionalDirectories`): counted.
    Directories,
    /// Every hook turned off, Olo Agent Armada's too (`disableAllHooks`).
    HooksOff,
    /// Codex's rules files (`.codex/rules/`): counted.
    Rules,
    /// Codex's developer instructions, set by the folder: they stand, and the agent's rules
    /// go with its first message.
    Instructions,
    /// A file in place of Codex's own instructions (`model_instructions_file`): its path.
    InstructionsFile,
    /// A kind this build doesn't know, from a newer daemon.
    #[serde(other)]
    Unknown,
}

/// Whose settings bring it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Whose {
    /// The agent's own folder's.
    #[default]
    Folder,
    /// The account's own (Codex's, in its home).
    Account,
}

impl Whose {
    pub fn is_folder(&self) -> bool {
        *self == Whose::Folder
    }
}

/// A file of a folder's settings that couldn't be read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unread {
    pub file: String,
    pub why: UnreadWhy,
    /// Where it stopped being read, where that is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

/// Why a file couldn't be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnreadWhy {
    /// Larger than is read (256 KiB).
    TooLarge,
    NotJson,
    NotToml,
    /// A FIFO, a device, a link: only a regular file is read.
    NotAFile,
    /// Couldn't be opened or read.
    Unreadable,
    #[serde(other)]
    Unknown,
}

impl UnreadWhy {
    /// In English, after "couldn't be read: ".
    pub fn said(self, line: Option<u32>) -> String {
        match (self, line) {
            (UnreadWhy::TooLarge, _) => "too large; not read".into(),
            (UnreadWhy::NotJson, Some(line)) => format!("not JSON (line {line})"),
            (UnreadWhy::NotJson, None) => "not JSON".into(),
            (UnreadWhy::NotToml, Some(line)) => format!("not TOML (line {line})"),
            (UnreadWhy::NotToml, None) => "not TOML".into(),
            (UnreadWhy::NotAFile, _) => "not a regular file".into(),
            (UnreadWhy::Unreadable | UnreadWhy::Unknown, _) => "couldn’t be opened".into(),
        }
    }
}

/// A list's names as a line says them: the first [`BRINGS_NAMED`], then "and N more".
pub fn names_said(names: &[String]) -> String {
    let shown = names.iter().take(BRINGS_NAMED).cloned().collect::<Vec<_>>().join(", ");
    match names.len().saturating_sub(BRINGS_NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// One clause of a start notice. Only the names printed in that clause
/// travel with Activity. A count can include more than those names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BringsClause {
    pub kind: BroughtKind,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub held_off: bool,
    pub count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

impl FolderBrings {
    /// In the order shown, with helpers counted alongside hooks. A held
    /// .mcp.json contributes one notice without any server names.
    pub fn clauses(&self, whose: Whose) -> Vec<BringsClause> {
        use BroughtKind as K;
        let mut clauses = Vec::new();
        let mut list = |kinds: &[K], held: Option<bool>| {
            let mut names = Vec::new();
            let mut count = 0;
            for item in self.of(whose, kinds).filter(|i| held.is_none_or(|h| h == i.held_off)) {
                if names.len() < BRINGS_NAMED {
                    names.push(self.name_of(item));
                }
                count += 1;
            }
            if count != 0 {
                clauses.push(BringsClause { kind: kinds[0], held_off: held == Some(true), count, names });
            }
        };
        list(&[K::Hook, K::Helper], None);
        list(&[K::HookUrl], None);
        if whose == Whose::Folder {
            list(&[K::McpServer], None);
            list(&[K::McpNamed], Some(false));
        }
        list(&[K::Plugin], Some(true));
        list(&[K::Plugin], Some(false));
        if whose == Whose::Folder {
            for kind in [K::Marketplace, K::ProviderEnv, K::Env, K::InstructionsFile] {
                list(&[kind], None);
            }
            if self.of(whose, &[K::McpNamed]).any(|i| i.held_off) {
                clauses.push(BringsClause { kind: K::McpNamed, held_off: true, count: 1, names: Vec::new() });
            }
            for kind in [K::Allow, K::Directories, K::Rules, K::Bypass, K::HooksOff, K::Instructions] {
                let count = match kind {
                    K::Allow | K::Directories | K::Rules => u64::from(self.counted(whose, kind)),
                    _ => u64::from(self.of(whose, &[kind]).next().is_some()),
                };
                if count != 0 {
                    clauses.push(BringsClause { kind, held_off: false, count, names: Vec::new() });
                }
            }
        }
        clauses
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.unread.is_empty()
    }

    /// Of `whose`, what is of `kinds`.
    pub fn of<'a>(&'a self, whose: Whose, kinds: &'a [BroughtKind]) -> impl Iterator<Item = &'a Brought> + 'a {
        self.items.iter().filter(move |b| b.whose == whose && kinds.contains(&b.kind))
    }

    /// The programs `whose` settings run of themselves: hooks' and helpers' commands.
    pub fn programs(&self, whose: Whose) -> usize {
        self.of(whose, &[BroughtKind::Hook, BroughtKind::Helper]).count()
    }

    /// Whether they bring a hook, of the folder's or the account's: what the agent's row
    /// says.
    pub fn has_hooks(&self) -> bool {
        self.items.iter().any(|b| matches!(b.kind, BroughtKind::Hook | BroughtKind::HookUrl))
    }

    /// The count of `whose` of `kind`, where it is counted.
    pub fn counted(&self, whose: Whose, kind: BroughtKind) -> u32 {
        self.of(whose, &[kind]).map(|b| b.count).sum()
    }

    /// Its sentences in English, as the start's event, `oa agent show` and a notice say them;
    /// the app says the same in the person's language. Only of `whose`.
    pub fn sentences(&self, whose: Whose) -> Vec<String> {
        use BroughtKind as K;
        let plural = |n: usize, one: &str, many: &str| if n == 1 { one.to_owned() } else { many.replace("{n}", &n.to_string()) };
        let mut said = Vec::new();
        let mut list = |kinds: &[BroughtKind], one: &str, many: &str, held: Option<bool>| {
            let names: Vec<String> = self.of(whose, kinds).filter(|b| held.is_none_or(|h| b.held_off == h)).map(|b| self.name_of(b)).collect();
            if !names.is_empty() {
                said.push(format!("{}: {}", plural(names.len(), one, many), names_said(&names)));
            }
        };
        match whose {
            Whose::Account => {
                list(&[K::Hook, K::Helper], "The account’s own Codex settings run 1 program", "The account’s own Codex settings run {n} programs", None);
                list(&[K::HookUrl], "The account’s own Codex settings send hooks to 1 host", "The account’s own Codex settings send hooks to {n} hosts", None);
                list(&[K::Plugin], "The account’s own Codex settings turn on 1 plugin, held off at its start", "The account’s own Codex settings turn on {n} plugins, held off at its start", Some(true));
                list(&[K::Plugin], "The account’s own Codex settings turn on 1 plugin", "The account’s own Codex settings turn on {n} plugins", Some(false));
            }
            Whose::Folder => {
                list(&[K::Hook, K::Helper], "This folder’s settings run 1 program", "This folder’s settings run {n} programs", None);
                list(&[K::HookUrl], "This folder’s settings send hooks to 1 host", "This folder’s settings send hooks to {n} hosts", None);
                list(&[K::McpServer], "This folder’s settings start 1 MCP server", "This folder’s settings start {n} MCP servers", None);
                list(&[K::McpNamed], "This folder’s .mcp.json names 1 MCP server", "This folder’s .mcp.json names {n} MCP servers", Some(false));
                list(&[K::Plugin], "This folder’s settings turn on 1 plugin, held off at its start", "This folder’s settings turn on {n} plugins, held off at its start", Some(true));
                list(&[K::Plugin], "This folder’s settings turn on 1 plugin", "This folder’s settings turn on {n} plugins", Some(false));
                list(&[K::Marketplace], "This folder’s settings add 1 plugin marketplace", "This folder’s settings add {n} plugin marketplaces", None);
                list(&[K::ProviderEnv], "This folder’s settings change where it signs in or sends its requests", "This folder’s settings change where it signs in or sends its requests", None);
                list(&[K::Env], "This folder’s settings set 1 environment variable", "This folder’s settings set {n} environment variables", None);
                list(&[K::InstructionsFile], "This folder’s settings replace Codex’s instructions with a file", "This folder’s settings replace Codex’s instructions with a file", None);
                if self.of(whose, &[K::McpNamed]).any(|b| b.held_off) {
                    said.push("Its folder’s MCP servers (.mcp.json): held off, with the account’s".to_owned());
                }
                let counted: [(K, &str, &str); 3] = [
                    (K::Allow, "This folder’s settings allow 1 kind of command unasked", "This folder’s settings allow {n} kinds of command unasked"),
                    (K::Directories, "This folder’s settings give it 1 more folder", "This folder’s settings give it {n} more folders"),
                    (K::Rules, "This folder has 1 Codex rules file", "This folder has {n} Codex rules files"),
                ];
                for (kind, one, many) in counted {
                    let n = self.counted(whose, kind) as usize;
                    if n > 0 {
                        said.push(plural(n, one, many));
                    }
                }
                if self.of(whose, &[K::Bypass]).next().is_some() {
                    said.push("This folder’s settings start it with no permission checks".to_owned());
                }
                if self.of(whose, &[K::HooksOff]).next().is_some() {
                    said.push("This folder’s settings turn every hook off, Olo Agent Armada’s too".to_owned());
                }
                if self.of(whose, &[K::Instructions]).next().is_some() {
                    said.push("Its folder’s developer instructions stand; Olo Agent Armada’s rules go with its first message".to_owned());
                }
                for u in &self.unread {
                    said.push(format!("{} couldn’t be read: {}", u.file, u.why.said(u.line)));
                }
            }
        }
        said
    }

    /// `b`'s name as a list says it: a server's with its program or host.
    pub fn name_of(&self, b: &Brought) -> String {
        if matches!(b.kind, BroughtKind::McpServer | BroughtKind::McpNamed) && !b.detail.is_empty() { format!("{} ({})", b.name, b.detail) } else { b.name.clone() }
    }

    /// Its whole line in English: the folder's sentences, then the account's.
    pub fn line(&self) -> String {
        let mut all = self.sentences(Whose::Folder);
        all.extend(self.sentences(Whose::Account));
        all.join(". ")
    }
}
