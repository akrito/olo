//! What an agent's start found its own folder's settings bring that runs as the account (and
//! Codex's, the account's own hooks and plugins), in the person's language: its start's line
//! (ARMADA-HOST-21). The same sentences as the daemon's (`FolderBrings::sentences`), each
//! here a literal of its own so every catalog has it.

use olo_armada_proto::{BringsClause, BroughtKind as K, FolderBrings, Unread, UnreadWhy, Whose};
use olo_kit::words::{count, fill};

/// The row's word for it, folded: where a hook is brought and programs run, how many, and
/// whose settings run them. None where no hook is brought.
pub fn row_part(b: &FolderBrings) -> Option<String> {
    if !b.has_hooks() {
        return None;
    }
    let (folder, account) = (b.programs(Whose::Folder) as u64, b.programs(Whose::Account) as u64);
    Some(match (folder, account) {
        (0, 0) => return None,
        // (Short: after its state in a narrow row, the count must show; the agent tab says
        // them whole. "starting · Folder settings run 3…" lost it at 1×, and
        // "2 folder/account…" its noun.)
        (n, 0) => count(n, "1 folder program", "{n} folder programs"),
        (0, n) => count(n, "1 account program", "{n} account programs"),
        (f, a) => count(f + a, "1 program brought", "{n} programs brought"),
    })
}

/// Its sentences, the folder's then the account's.
pub fn sentences(b: &FolderBrings) -> Vec<String> {
    let mut said = clauses(Whose::Folder, &b.clauses(Whose::Folder), &b.unread);
    said.extend(clauses(Whose::Account, &b.clauses(Whose::Account), &[]));
    said
}

/// The Agent tab and Activity use the same sentences. Activity gets
/// only the names shown at startup, with a count for the rest.
pub fn clauses(whose: Whose, clauses: &[BringsClause], unread: &[Unread]) -> Vec<String> {
    let mut said = Vec::new();
    for clause in clauses {
        let n = clause.count;
        let sentence = match (whose, clause.kind, clause.held_off) {
            (Whose::Folder, K::Hook, _) => count(n, "This folder’s settings run 1 program: {}", "This folder’s settings run {n} programs: {}"),
            (Whose::Folder, K::HookUrl, _) => count(n, "This folder’s settings send hooks to 1 host: {}", "This folder’s settings send hooks to {n} hosts: {}"),
            (Whose::Folder, K::McpServer, _) => count(n, "This folder’s settings start 1 MCP server: {}", "This folder’s settings start {n} MCP servers: {}"),
            (Whose::Folder, K::McpNamed, false) => count(n, "This folder’s .mcp.json names 1 MCP server: {}", "This folder’s .mcp.json names {n} MCP servers: {}"),
            (Whose::Folder, K::Plugin, true) => count(n, "This folder’s settings turn on 1 plugin, held off at its start: {}", "This folder’s settings turn on {n} plugins, held off at its start: {}"),
            (Whose::Folder, K::Plugin, false) => count(n, "This folder’s settings turn on 1 plugin: {}", "This folder’s settings turn on {n} plugins: {}"),
            (Whose::Folder, K::Marketplace, _) => count(n, "This folder’s settings add 1 plugin marketplace: {}", "This folder’s settings add {n} plugin marketplaces: {}"),
            (Whose::Folder, K::ProviderEnv, _) => olo_kit::tr!("This folder’s settings change where it signs in or sends its requests: {}").to_owned(),
            (Whose::Folder, K::Env, _) => count(n, "This folder’s settings set 1 environment variable: {}", "This folder’s settings set {n} environment variables: {}"),
            (Whose::Folder, K::InstructionsFile, _) => olo_kit::tr!("This folder’s settings replace Codex’s instructions with a file: {}").to_owned(),
            (Whose::Account, K::Hook, _) => count(n, "The account’s own Codex settings run 1 program: {}", "The account’s own Codex settings run {n} programs: {}"),
            (Whose::Account, K::HookUrl, _) => count(n, "The account’s own Codex settings send hooks to 1 host: {}", "The account’s own Codex settings send hooks to {n} hosts: {}"),
            (Whose::Account, K::Plugin, true) => {
                count(n, "The account’s own Codex settings turn on 1 plugin, held off at its start: {}", "The account’s own Codex settings turn on {n} plugins, held off at its start: {}")
            }
            (Whose::Account, K::Plugin, false) => count(n, "The account’s own Codex settings turn on 1 plugin: {}", "The account’s own Codex settings turn on {n} plugins: {}"),
            (Whose::Folder, K::McpNamed, true) => olo_kit::tr!("Its folder’s MCP servers (.mcp.json): held off, with the account’s").to_owned(),
            (Whose::Folder, K::Allow, _) => count(n, "This folder’s settings allow 1 kind of command unasked", "This folder’s settings allow {n} kinds of command unasked"),
            (Whose::Folder, K::Directories, _) => count(n, "This folder’s settings give it 1 more folder", "This folder’s settings give it {n} more folders"),
            (Whose::Folder, K::Rules, _) => count(n, "This folder has 1 Codex rules file", "This folder has {n} Codex rules files"),
            (Whose::Folder, K::Bypass, _) => olo_kit::tr!("This folder’s settings start it with no permission checks").to_owned(),
            (Whose::Folder, K::HooksOff, _) => olo_kit::tr!("This folder’s settings turn every hook off, Olo Agent Armada’s too").to_owned(),
            (Whose::Folder, K::Instructions, _) => olo_kit::tr!("Its folder’s developer instructions stand; Olo Agent Armada’s rules go with its first message").to_owned(),
            _ => continue,
        };
        if clause.names.is_empty() {
            said.push(sentence);
        } else {
            let shown = clause.names.join(", ");
            let names = match n.saturating_sub(clause.names.len() as u64) {
                0 => shown,
                more => olo_kit::tr!("{} and {} more", shown, more).to_owned(),
            };
            said.push(fill(&sentence, &[&names]));
        }
    }
    for u in unread {
        let why = match (u.why, u.line) {
            (UnreadWhy::TooLarge, _) => olo_kit::tr!("too large; not read").to_owned(),
            (UnreadWhy::NotJson, Some(line)) => olo_kit::tr!("not JSON (line {})", line).to_owned(),
            (UnreadWhy::NotJson, None) => olo_kit::tr!("not JSON").to_owned(),
            (UnreadWhy::NotToml, Some(line)) => olo_kit::tr!("not TOML (line {})", line).to_owned(),
            (UnreadWhy::NotToml, None) => olo_kit::tr!("not TOML").to_owned(),
            (UnreadWhy::NotAFile, _) => olo_kit::tr!("not a regular file").to_owned(),
            (UnreadWhy::Unreadable | UnreadWhy::Unknown, _) => olo_kit::tr!("couldn’t be opened").to_owned(),
        };
        said.push(olo_kit::tr!("{} couldn’t be read: {}", u.file, why).to_owned());
    }
    said
}

/// Why a Codex agent's run went without Olo Agent Armada's hooks, as its start's line says
/// it: the first sentence under its name.
pub fn unhooked(why: olo_armada_proto::CodexUnhooked) -> String {
    use olo_armada_proto::CodexUnhooked as U;
    let flag = "--dangerously-bypass-hook-trust";
    match why {
        U::NotSaid => olo_kit::tr!("Started without Olo Agent Armada’s hooks: its Codex didn’t say it takes {}, so its messages are typed and its boxes read from its screen", flag).to_owned(),
        U::Refused => olo_kit::tr!("Started without Olo Agent Armada’s hooks: its Codex refused {} as it started, so its messages are typed and its boxes read from its screen", flag).to_owned(),
        U::Unrun => olo_kit::tr!("Started without Olo Agent Armada’s hooks: its Codex couldn’t be run to ask whether it takes {}, so its messages are typed and its boxes read from its screen", flag).to_owned(),
        U::Other => olo_kit::tr!("Started without Olo Agent Armada’s hooks, so its messages are typed and its boxes read from its screen").to_owned(),
    }
}

/// What the agent tab's head says of its start, under its name: why a Codex run went without
/// Olo Agent Armada's hooks, then what its folder's settings (and the account's) bring that
/// runs as the account. Empty where there is nothing to say.
pub fn head(with: &olo_armada_proto::StartedWith) -> Vec<String> {
    let mut said: Vec<String> = with.codex_unhooked.map(unhooked).into_iter().collect();
    said.extend(with.brings.as_deref().map(sentences).unwrap_or_default());
    said
}
