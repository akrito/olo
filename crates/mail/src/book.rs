//! The mail kept, as Mail shows it: each account's messages once
//! however many of its mailboxes have them (Gmail's INBOX and All Mail
//! are one message: its Message-ID), in conversations (Gmail's own
//! thread ids where it gives them; else the References and In-Reply-To
//! that tie a reply to what it answers, RFC 5256's REFERENCES; and a
//! reply that says neither, "Re:" to a subject the account has), the
//! newest first; the places they're seen in (every account's inboxes
//! together, what's unread, starred, snoozed, sent, drafts, archived and
//! in the trash, and each account's own mailboxes and labels) with how
//! many conversations in each are unread; and what a search finds.
//! Worked out off the UI thread (`Book::new`), and read from anywhere.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::{
    Account,
    mime::Person,
    store::{Flags, Folder, Kept, Role, Snooze, Summary, fnv, key_of},
};

/// The places that gather every account's mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Gathered {
    Inboxes,
    Unread,
    Starred,
    Snoozed,
    Sent,
    Drafts,
    Archive,
    Trash,
}

impl Gathered {
    pub const ALL: [Gathered; 8] = [Gathered::Inboxes, Gathered::Unread, Gathered::Starred, Gathered::Snoozed, Gathered::Sent, Gathered::Drafts, Gathered::Archive, Gathered::Trash];

    /// How it's called.
    pub fn name(self) -> &'static str {
        match self {
            Gathered::Inboxes => "All Inboxes",
            Gathered::Unread => "Unread",
            Gathered::Starred => "Starred",
            Gathered::Snoozed => "Snoozed",
            Gathered::Sent => "Sent",
            Gathered::Drafts => "Drafts",
            Gathered::Archive => "Archive",
            Gathered::Trash => "Trash",
        }
    }

    /// Its id, as agents and the saved state name it.
    pub fn id(self) -> &'static str {
        match self {
            Gathered::Inboxes => "inboxes",
            Gathered::Unread => "unread",
            Gathered::Starred => "starred",
            Gathered::Snoozed => "snoozed",
            Gathered::Sent => "sent",
            Gathered::Drafts => "drafts",
            Gathered::Archive => "archive",
            Gathered::Trash => "trash",
        }
    }

    pub fn by_id(id: &str) -> Option<Gathered> {
        Gathered::ALL.into_iter().find(|g| g.id().eq_ignore_ascii_case(id) || g.name().eq_ignore_ascii_case(id))
    }
}

/// A place the list shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Place {
    /// Every account's, together.
    All { of: Gathered },
    /// One account's mailbox (its id, [`Account::id`]; the mailbox's
    /// name).
    Folder { account: String, folder: String },
}

impl Default for Place {
    fn default() -> Self {
        Place::All { of: Gathered::Inboxes }
    }
}

/// Where a message is kept in its account: which mailbox (its place in
/// the account's), its UID there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Copy {
    pub folder: usize,
    pub uid: u32,
    /// What this copy's own flags say (a server of separate copies:
    /// starred in one, not another; a flag taken back only where it was
    /// changed: Astra's review).
    pub seen: bool,
    pub flagged: bool,
}

/// A message, once, wherever its account keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct Letter {
    pub account: usize,
    /// The same in every process (`store::key_of`).
    pub key: String,
    pub copies: Vec<Copy>,
    pub s: Summary,
}

impl Letter {
    pub fn unread(&self) -> bool {
        !self.s.flags.seen
    }
}

/// A conversation.
#[derive(Debug, Clone, PartialEq)]
pub struct Thread {
    /// Its oldest letter's key: what it's known by.
    pub key: String,
    pub account: usize,
    /// Its letters (in `Book::letters`), the oldest first.
    pub letters: Vec<usize>,
    pub subject: String,
    /// Its newest letter's date.
    pub latest: i64,
    /// How many of its letters are unread.
    pub unread: usize,
    pub flagged: bool,
    pub attachments: bool,
    /// The mailboxes (of its account) its letters are in.
    pub folders: Vec<usize>,
    /// It's snoozed until then.
    pub snoozed: Option<i64>,
}

/// An account and its mailboxes, as kept.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Mailboxes {
    pub account: Account,
    pub folders: Vec<Folder>,
    /// The saved version of the account they were read from
    /// ([`crate::store::Kept::reach`]).
    pub reach: Option<String>,
}

impl Mailboxes {
    /// Its mailbox for `role`, if it has one (Gmail's archive is All Mail).
    pub fn role(&self, role: Role) -> Option<usize> {
        self.folders.iter().position(|f| f.role == role)
    }

    /// Where an archived message goes: Fastmail's Archive, Gmail's All
    /// Mail.
    pub fn archive(&self) -> Option<usize> {
        self.role(Role::Archive).or_else(|| self.role(Role::All))
    }
}

/// What's kept, read.
#[derive(Debug, Clone, Default)]
pub struct Book {
    pub accounts: Vec<Mailboxes>,
    pub letters: Vec<Letter>,
    /// The newest first.
    pub threads: Vec<Thread>,
    /// Now, as it was worked out for (snoozes ended by then).
    pub now: i64,
    by_key: HashMap<String, usize>,
    thread_of: Vec<usize>,
}

/// The Message-IDs Gmail's messages among `summaries` share with
/// another of Gmail's (two Gmail ids, one Message-ID).
pub fn shared_ids<'a>(summaries: impl Iterator<Item = &'a Summary>) -> std::collections::HashSet<String> {
    let mut first: HashMap<&str, u64> = HashMap::new();
    let mut shared = std::collections::HashSet::new();
    for s in summaries {
        let Some(g) = s.gm_id.filter(|_| !s.id.is_empty()) else { continue };
        match first.get(s.id.as_str()) {
            Some(&h) if h != g => {
                shared.insert(s.id.clone());
            }
            Some(_) => {}
            None => {
                first.insert(&s.id, g);
            }
        }
    }
    shared
}

/// A letter's key, as the book names it: by its Message-ID (its mailbox
/// and number where it has none), or, one of Gmail's messages sharing
/// its Message-ID with another (`shared`), by its Gmail id too.
pub fn letter_key(account: &str, s: &Summary, folder: &str, validity: u32, shared: &std::collections::HashSet<String>) -> String {
    match s.gm_id {
        Some(g) if shared.contains(&s.id) => key_of(account, &format!("{}\u{1}{g}", s.id), "", 0, 0),
        _ => key_of(account, &s.id, folder, validity, s.uid),
    }
}

/// A subject without what replies and forwards put before it.
pub fn base_subject(subject: &str) -> String {
    let mut s = subject.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        let cut = ["re:", "fwd:", "fw:", "aw:", "sv:", "re[2]:", "[fwd:"].iter().find(|p| lower.starts_with(**p)).map(|p| p.len());
        match cut {
            Some(n) => s = s[n..].trim_start(),
            None => break,
        }
    }
    s.to_lowercase()
}

/// A union of sets, for tying messages into conversations.
struct Tie(Vec<usize>);

impl Tie {
    fn find(&mut self, i: usize) -> usize {
        let mut r = i;
        while self.0[r] != r {
            r = self.0[r];
        }
        let mut j = i;
        while self.0[j] != r {
            let next = self.0[j];
            self.0[j] = r;
            j = next;
        }
        r
    }

    fn join(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b)] = a.min(b);
        }
    }
}

/// How a mailbox's role ranks for which copy of a letter speaks for it
/// (its flags and UID for changing it).
fn rank(role: Role) -> u8 {
    match role {
        Role::Inbox => 0,
        Role::Sent => 1,
        Role::Drafts => 2,
        Role::Other => 3,
        Role::Archive | Role::All => 4,
        Role::Junk => 5,
        Role::Trash => 6,
        Role::Virtual => 7,
    }
}

impl Book {
    /// What's kept, read: `snoozed` as they stand at `now`.
    pub fn new(kept: Vec<Kept>, snoozed: &[Snooze], now: i64) -> Book {
        let mut accounts = Vec::new();
        let mut letters: Vec<Letter> = Vec::new();
        let mut by_key: HashMap<String, usize> = HashMap::new();
        for (a, k) in kept.into_iter().enumerate() {
            let folders: Vec<Folder> = k.folders.iter().map(|(f, _)| f.clone()).collect();
            // (The copies of a role that speaks for a letter first.)
            let mut order: Vec<usize> = (0..folders.len()).collect();
            order.sort_by_key(|&i| rank(folders[i].role));
            let mut boxes: Vec<Option<Vec<Summary>>> = k.folders.into_iter().map(|(_, m)| Some(m)).collect();
            // (Gmail's messages that share a Message-ID with another of its
            // own (an import's): each keyed by its Gmail id, every one of
            // them, whichever mailbox is read first. The first read kept
            // the plain key, and which was first followed the mailboxes: a
            // move later, the other had it, and the body kept for the first
            // was shown and quoted as the second's: Astra's and Neon's
            // reviews.)
            let shared = shared_ids(boxes.iter().flatten().flatten());
            for fi in order {
                if folders[fi].role == Role::Virtual {
                    continue;
                }
                for s in boxes[fi].take().unwrap_or_default() {
                    let key = letter_key(&k.account.id(), &s, &folders[fi].name, folders[fi].validity, &shared);
                    match by_key.get(&key) {
                        Some(&i) => {
                            let l = &mut letters[i];
                            l.copies.push(Copy { folder: fi, uid: s.uid, seen: s.flags.seen, flagged: s.flags.flagged });
                            // (Separate copies, Fastmail's: starred and
                            // answered if any is; read as the copy that
                            // speaks for it says. Gmail's copies are one
                            // message, kept alike: `sync::act_in`.)
                            l.s.flags.flagged |= s.flags.flagged;
                            l.s.flags.answered |= s.flags.answered;
                            l.s.attachments = l.s.attachments.max(s.attachments);
                        }
                        None => {
                            by_key.insert(key.clone(), letters.len());
                            let copy = Copy { folder: fi, uid: s.uid, seen: s.flags.seen, flagged: s.flags.flagged };
                            letters.push(Letter { account: a, key, copies: vec![copy], s });
                        }
                    }
                }
            }
            accounts.push(Mailboxes { account: k.account, folders, reach: k.reach });
        }
        let mut book = Book { accounts, letters, threads: Vec::new(), now, by_key, thread_of: Vec::new() };
        book.tie(snoozed);
        book
    }

    /// The letters tied into conversations, and each conversation's sums.
    fn tie(&mut self, snoozed: &[Snooze]) {
        let n = self.letters.len();
        let mut ids: HashMap<(usize, String), usize> = HashMap::new();
        let mut next = n;
        let mut slots: Vec<(usize, usize)> = Vec::new();
        for (i, l) in self.letters.iter().enumerate() {
            if !l.s.id.is_empty() {
                ids.insert((l.account, l.s.id.clone()), i);
            }
        }
        // (Each reference ties the letter to it, and so to every other
        // letter that refers to it, there or not. A letter Gmail says the
        // conversation of goes by Gmail's word alone: two of its
        // conversations that share an earlier reference stay two, and an
        // archive of one never takes the other.)
        for (i, l) in self.letters.iter().enumerate() {
            if l.s.thread.is_some() {
                continue;
            }
            for r in l.s.references.iter().chain(std::iter::once(&l.s.in_reply_to)).filter(|r| !r.is_empty()) {
                let j = *ids.entry((l.account, r.clone())).or_insert_with(|| {
                    next += 1;
                    next - 1
                });
                slots.push((i, j));
            }
        }
        let mut tie = Tie((0..next.max(n)).collect());
        for (a, b) in slots {
            tie.join(a, b);
        }
        // Gmail's own conversations.
        let mut gmail: HashMap<(usize, u64), usize> = HashMap::new();
        for (i, l) in self.letters.iter().enumerate() {
            if let Some(t) = l.s.thread {
                match gmail.get(&(l.account, t)) {
                    Some(&j) => tie.join(i, j),
                    None => {
                        gmail.insert((l.account, t), i);
                    }
                }
            }
        }
        // A reply that says nothing of what it answers: to the subject's.
        let mut subjects: HashMap<(usize, String), usize> = HashMap::new();
        let mut by_date: Vec<usize> = (0..n).collect();
        by_date.sort_by_key(|&i| self.letters[i].s.date);
        for &i in &by_date {
            let l = &self.letters[i];
            let base = base_subject(&l.s.subject);
            if base.is_empty() {
                continue;
            }
            let replying = base != l.s.subject.trim().to_lowercase();
            let lone = l.s.references.is_empty() && l.s.in_reply_to.is_empty() && l.s.thread.is_none();
            match subjects.get(&(l.account, base.clone())) {
                Some(&j) if replying && lone && (l.s.date - self.letters[j].s.date).abs() < 60 * 86_400 => tie.join(i, j),
                _ => {
                    subjects.insert((l.account, base), i);
                }
            }
        }
        // The conversations.
        let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
        for i in 0..n {
            groups.entry(tie.find(i)).or_default().push(i);
        }
        let mut threads: Vec<Thread> = groups
            .into_values()
            .map(|mut letters| {
                letters.sort_by_key(|&i| (self.letters[i].s.date, self.letters[i].s.uid));
                let first = &self.letters[letters[0]];
                let latest = letters.iter().map(|&i| self.letters[i].s.date).max().unwrap_or(0);
                let mut folders: Vec<usize> = letters.iter().flat_map(|&i| self.letters[i].copies.iter().map(|c| c.folder)).collect();
                folders.sort_unstable();
                folders.dedup();
                // (The subject as the conversation began.)
                let subject = letters.iter().map(|&i| self.letters[i].s.subject.trim()).find(|s| !s.is_empty()).unwrap_or("").to_owned();
                Thread {
                    key: first.key.clone(),
                    account: first.account,
                    subject,
                    latest,
                    unread: letters.iter().filter(|&&i| self.letters[i].unread()).count(),
                    flagged: letters.iter().any(|&i| self.letters[i].s.flags.flagged),
                    attachments: letters.iter().any(|&i| self.letters[i].s.attachments > 0),
                    folders,
                    snoozed: None,
                    letters,
                }
            })
            .collect();
        // Snoozed: until its time, and while nothing came after it was.
        for t in &mut threads {
            let account = self.accounts[t.account].account.id();
            let ids: Vec<&str> = t.letters.iter().map(|&i| self.letters[i].s.id.as_str()).collect();
            // (Snoozed in this saved version of the account: one of
            // another hides nothing of this one's.)
            let reach = &self.accounts[t.account].reach;
            if let Some(s) = snoozed.iter().find(|s| s.account.eq_ignore_ascii_case(&account) && s.reach == *reach && s.ids.iter().any(|id| ids.contains(&id.as_str())))
                && s.until > self.now
                && t.latest <= s.at
            {
                t.snoozed = Some(s.until);
            }
        }
        threads.sort_by(|a, b| b.latest.cmp(&a.latest).then_with(|| a.key.cmp(&b.key)));
        let mut thread_of = vec![0; n];
        for (ti, t) in threads.iter().enumerate() {
            for &l in &t.letters {
                thread_of[l] = ti;
            }
        }
        self.threads = threads;
        self.thread_of = thread_of;
    }

    /// A letter's flags as the app has just changed them, before the
    /// server and what's kept say so (a change on its way): its
    /// conversation's sums again.
    pub fn set_flags(&mut self, letter: usize, seen: Option<bool>, flagged: Option<bool>) {
        let Some(l) = self.letters.get_mut(letter) else { return };
        if let Some(s) = seen {
            l.s.flags.seen = s;
        }
        if let Some(f) = flagged {
            l.s.flags.flagged = f;
        }
        if let Some(t) = self.thread_of(letter) {
            self.sums(t);
        }
    }

    /// A letter moved as the app has just moved it: out of mailbox
    /// `from` (of its account; None: it stays everywhere), into `to` (a
    /// copy whose UID isn't known yet).
    pub fn move_letter(&mut self, letter: usize, from: Option<usize>, to: Option<usize>) {
        let Some(l) = self.letters.get_mut(letter) else { return };
        if let Some(f) = from {
            l.copies.retain(|c| c.folder != f);
        }
        if let Some(t) = to
            && !l.copies.iter().any(|c| c.folder == t)
        {
            let (seen, flagged) = (l.s.flags.seen, l.s.flags.flagged);
            l.copies.push(Copy { folder: t, uid: 0, seen, flagged });
        }
        if let Some(t) = self.thread_of(letter) {
            self.sums(t);
        }
    }

    /// The snoozes as they are now.
    pub fn snooze(&mut self, snoozed: &[Snooze]) {
        for ti in 0..self.threads.len() {
            let t = &self.threads[ti];
            let account = self.accounts[t.account].account.id();
            let ids: Vec<&str> = t.letters.iter().map(|&i| self.letters[i].s.id.as_str()).collect();
            let until = snoozed
                .iter()
                .find(|s| s.account.eq_ignore_ascii_case(&account) && s.reach == self.accounts[t.account].reach && s.ids.iter().any(|id| ids.contains(&id.as_str())))
                .filter(|s| s.until > self.now && t.latest <= s.at)
                .map(|s| s.until);
            self.threads[ti].snoozed = until;
        }
    }

    /// A conversation's sums worked out again from its letters.
    fn sums(&mut self, ti: usize) {
        let Some(t) = self.threads.get(ti) else { return };
        let letters = t.letters.clone();
        let mut folders: Vec<usize> = letters.iter().flat_map(|&i| self.letters[i].copies.iter().map(|c| c.folder)).collect();
        folders.sort_unstable();
        folders.dedup();
        let t = &mut self.threads[ti];
        t.unread = letters.iter().filter(|&&i| self.letters[i].unread()).count();
        t.flagged = letters.iter().any(|&i| self.letters[i].s.flags.flagged);
        t.folders = folders;
    }

    /// The letter with this key.
    pub fn letter(&self, key: &str) -> Option<usize> {
        self.by_key.get(key).copied()
    }

    /// The conversation a letter is in.
    pub fn thread_of(&self, letter: usize) -> Option<usize> {
        self.thread_of.get(letter).copied().filter(|_| letter < self.letters.len())
    }

    /// The conversation known by `key`, or holding the letter of `key`.
    pub fn thread(&self, key: &str) -> Option<usize> {
        self.threads.iter().position(|t| t.key == key).or_else(|| self.letter(key).and_then(|l| self.thread_of(l)))
    }

    /// The account `word` names: its id ([`Account::id`]), or its
    /// address where no other account has it (an agent's word, a
    /// person's).
    pub fn account(&self, word: &str) -> Option<usize> {
        self.accounts.iter().position(|a| a.account.is(word)).or_else(|| {
            let mut of = self.accounts.iter().enumerate().filter(|(_, a)| a.account.address.eq_ignore_ascii_case(word));
            match (of.next(), of.next()) {
                (Some((i, _)), None) => Some(i),
                _ => None,
            }
        })
    }

    /// The roles of the mailboxes a conversation is in.
    fn roles<'a>(&'a self, t: &'a Thread) -> impl Iterator<Item = Role> + 'a {
        let folders = &self.accounts[t.account].folders;
        t.folders.iter().filter_map(move |&f| folders.get(f).map(|f| f.role))
    }

    /// Whether `t` is in `role`'s mailbox.
    pub fn in_role(&self, t: &Thread, role: Role) -> bool {
        self.roles(t).any(|r| r == role)
    }

    /// Whether the conversation shows in `place`.
    pub fn shows(&self, t: &Thread, place: &Place) -> bool {
        let gone = self.in_role(t, Role::Trash) && !self.roles(t).any(|r| matches!(r, Role::Inbox | Role::Sent | Role::Other | Role::Drafts)) || self.only_junk(t);
        match place {
            Place::All { of } => match of {
                Gathered::Inboxes => self.in_role(t, Role::Inbox) && t.snoozed.is_none(),
                Gathered::Unread => t.unread > 0 && !gone && t.snoozed.is_none(),
                Gathered::Starred => t.flagged && !gone,
                Gathered::Snoozed => t.snoozed.is_some(),
                Gathered::Sent => self.in_role(t, Role::Sent),
                Gathered::Drafts => self.in_role(t, Role::Drafts),
                // Archived: Fastmail's Archive, Gmail's All Mail, less
                // what's in the inbox, the trash or the junk.
                Gathered::Archive => {
                    (self.in_role(t, Role::Archive) || self.in_role(t, Role::All))
                        && !self.in_role(t, Role::Inbox)
                        && !self.in_role(t, Role::Trash)
                        && !self.in_role(t, Role::Junk)
                        && t.snoozed.is_none()
                }
                Gathered::Trash => self.in_role(t, Role::Trash),
            },
            Place::Folder { account, folder } => {
                let a = &self.accounts[t.account];
                a.account.is(account)
                    && t.folders.iter().any(|&f| a.folders.get(f).is_some_and(|x| x.name == *folder))
                    && !(a.folders.iter().find(|f| f.name == *folder).is_some_and(|f| f.role == Role::Inbox) && t.snoozed.is_some())
            }
        }
    }

    fn only_junk(&self, t: &Thread) -> bool {
        self.in_role(t, Role::Junk) && !self.roles(t).any(|r| matches!(r, Role::Inbox | Role::Sent))
    }

    /// The conversations `place` shows, the newest first (a snoozed
    /// one's, its time).
    pub fn list(&self, place: &Place) -> Vec<usize> {
        let mut out: Vec<usize> = (0..self.threads.len()).filter(|&i| self.shows(&self.threads[i], place)).collect();
        if *place == (Place::All { of: Gathered::Snoozed }) {
            out.sort_by_key(|&i| self.threads[i].snoozed.unwrap_or(0));
        }
        out
    }

    /// How many conversations `place` has unread (Snoozed, Sent, Drafts
    /// and Trash count none: nothing there is waiting).
    pub fn unread(&self, place: &Place) -> usize {
        match place {
            Place::All { of: Gathered::Snoozed | Gathered::Sent | Gathered::Drafts | Gathered::Trash | Gathered::Archive | Gathered::Starred } => 0,
            Place::Folder { account, folder } => {
                let role = self.account(account).and_then(|a| self.accounts[a].folders.iter().find(|f| f.name == *folder)).map(|f| f.role);
                if matches!(role, Some(Role::Sent | Role::Drafts | Role::Trash | Role::Junk | Role::All | Role::Archive)) {
                    return 0;
                }
                self.threads.iter().filter(|t| t.unread > 0 && self.shows(t, place)).count()
            }
            _ => self.threads.iter().filter(|t| t.unread > 0 && self.shows(t, place)).count(),
        }
    }

    /// An account's mailboxes as its section lists them: the inbox, the
    /// ones of a role in the order a person looks for them, then their
    /// own by name (Gmail's views of what's elsewhere left out).
    pub fn folders_of(&self, account: usize) -> Vec<usize> {
        let Some(a) = self.accounts.get(account) else { return Vec::new() };
        let order = |r: Role| match r {
            Role::Inbox => 0,
            Role::Drafts => 1,
            Role::Sent => 2,
            Role::Archive | Role::All => 3,
            Role::Junk => 4,
            Role::Trash => 5,
            Role::Other => 6,
            Role::Virtual => 7,
        };
        let mut out: Vec<usize> = (0..a.folders.len()).filter(|&i| a.folders[i].role != Role::Virtual).collect();
        out.sort_by_key(|&i| (order(a.folders[i].role), a.folders[i].shown().to_lowercase()));
        out
    }

    /// The people of a conversation, as a list's first line says them:
    /// who wrote, in order, each once (the person themself, "me").
    pub fn people(&self, t: &Thread) -> Vec<Person> {
        let me = &self.accounts[t.account].account.address;
        let mut out: Vec<Person> = Vec::new();
        for &i in &t.letters {
            let l = &self.letters[i];
            let p = if l.s.from.address.eq_ignore_ascii_case(me) { Person::new("me", me.clone()) } else { l.s.from.clone() };
            if !out.iter().any(|q| q.address.eq_ignore_ascii_case(&p.address)) {
                out.push(p);
            }
        }
        out
    }

    /// The conversation's newest letter.
    pub fn newest(&self, t: &Thread) -> &Letter {
        &self.letters[*t.letters.last().unwrap_or(&0)]
    }

    /// What `query` finds of `place`'s conversations (its words in a
    /// subject, a name, an address or the first words; its filters).
    pub fn find(&self, place: &Place, query: &Query) -> Vec<usize> {
        let everywhere = query.anywhere;
        // (Searched everywhere, the trash and the junk are left out: but
        // not when they're what's asked for, `in:trash`, `in:junk`.)
        let asked = |role: Role| query.within == Some(role);
        (0..self.threads.len())
            .filter(|&i| {
                let t = &self.threads[i];
                let left_out = !asked(Role::Trash) && self.in_role(t, Role::Trash) || !asked(Role::Junk) && self.only_junk(t);
                (everywhere && !left_out || self.shows(t, place)) && self.matches(t, query)
            })
            .collect()
    }

    /// Whether conversation `t`, found by a server for `query`'s words,
    /// belongs with what `query` finds of `place`: its place, and every
    /// filter but the words (which the server read the whole of): a
    /// server's find in the inbox was shown for `in:trash`, read ones for
    /// `is:unread` (Astra's review).
    pub fn found_belongs(&self, t: usize, place: &Place, query: &Query) -> bool {
        let Some(t) = self.threads.get(t) else { return false };
        let filters = Query { words: Vec::new(), ..query.clone() };
        (query.anywhere || query.within.is_some() || self.shows(t, place)) && self.matches(t, &filters)
    }

    fn matches(&self, t: &Thread, q: &Query) -> bool {
        if q.unread == Some(true) && t.unread == 0 || q.unread == Some(false) && t.unread > 0 {
            return false;
        }
        if q.starred.is_some_and(|s| s != t.flagged) || q.attachment.is_some_and(|a| a != t.attachments) {
            return false;
        }
        // (`in:archive`: what Archive shows, Gmail's All Mail less its
        // inbox's, trash's and junk's too.)
        let within = match q.within {
            Some(Role::Archive) => self.shows(t, &Place::All { of: Gathered::Archive }),
            Some(role) => self.roles(t).any(|r| r == role),
            None => true,
        };
        if !within {
            return false;
        }
        let has = |hay: &str, needle: &str| hay.to_lowercase().contains(needle);
        let letters = || t.letters.iter().map(|&i| &self.letters[i].s);
        let person = |p: &Person, w: &str| has(&p.name, w) || has(&p.address, w);
        q.from.iter().all(|w| letters().any(|s| person(&s.from, w)))
            && q.to.iter().all(|w| letters().any(|s| s.to.iter().chain(&s.cc).any(|p| person(p, w))))
            && q.subject.iter().all(|w| has(&t.subject, w))
            && q.words.iter().all(|w| has(&t.subject, w) || letters().any(|s| person(&s.from, w) || s.to.iter().any(|p| person(p, w)) || has(&s.snippet, w)))
    }

    /// A short line for each conversation, for an agent and the
    /// assistant: when, who, the subject, its state.
    pub fn line(&self, t: &Thread) -> String {
        let who: Vec<String> = self.people(t).iter().map(|p| p.shown().to_owned()).collect();
        let mut marks = Vec::new();
        if t.unread > 0 {
            marks.push(format!("{} unread", t.unread));
        }
        if t.flagged {
            marks.push("starred".to_owned());
        }
        if t.attachments {
            marks.push("attachments".to_owned());
        }
        if t.snoozed.is_some() {
            marks.push("snoozed".to_owned());
        }
        format!("{} | {} | {}{}", who.join(", "), t.subject, t.letters.len(), if marks.is_empty() { String::new() } else { format!(" | {}", marks.join(", ")) })
    }
}

/// A search: its words, and its filters (Fastmail's and Gmail's words:
/// `from:`, `to:`, `subject:`, `has:attachment`, `is:unread`, `is:read`,
/// `is:starred`, `in:sent`; `in:anywhere` looks beyond the place shown).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub words: Vec<String>,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub subject: Vec<String>,
    pub unread: Option<bool>,
    pub starred: Option<bool>,
    pub attachment: Option<bool>,
    pub within: Option<Role>,
    pub anywhere: bool,
}

impl Query {
    pub fn parse(text: &str) -> Query {
        let mut q = Query::default();
        let mut words: Vec<String> = Vec::new();
        // ("Words in quotes" are one.)
        let mut quoted = false;
        let mut word = String::new();
        for c in text.chars() {
            match c {
                '"' => quoted = !quoted,
                c if c.is_whitespace() && !quoted => {
                    if !word.is_empty() {
                        words.push(std::mem::take(&mut word));
                    }
                }
                c => word.push(c),
            }
        }
        if !word.is_empty() {
            words.push(word);
        }
        for w in words {
            let lower = w.to_lowercase();
            match lower.split_once(':') {
                Some(("from", v)) if !v.is_empty() => q.from.push(v.to_owned()),
                Some(("to", v)) if !v.is_empty() => q.to.push(v.to_owned()),
                Some(("subject", v)) if !v.is_empty() => q.subject.push(v.to_owned()),
                Some(("has", "attachment" | "attachments")) => q.attachment = Some(true),
                Some(("is", "unread")) => q.unread = Some(true),
                Some(("is", "read")) => q.unread = Some(false),
                Some(("is", "starred" | "flagged")) => q.starred = Some(true),
                Some(("in", "anywhere" | "all")) => q.anywhere = true,
                Some(("in", v)) => {
                    q.anywhere = true;
                    q.within = Some(match v {
                        "inbox" => Role::Inbox,
                        "sent" => Role::Sent,
                        "drafts" => Role::Drafts,
                        "trash" => Role::Trash,
                        "junk" | "spam" => Role::Junk,
                        "archive" => Role::Archive,
                        _ => Role::Other,
                    });
                }
                _ => q.words.push(lower),
            }
        }
        q
    }

    /// It looks for nothing.
    pub fn is_empty(&self) -> bool {
        *self == Query::default()
    }

    /// The same search asked of a server (IMAP's SEARCH keys): what it
    /// can say of words and who; the flags are the book's to sort out.
    pub fn imap(&self) -> String {
        let q = |s: &str| crate::quoted(s);
        let mut keys: Vec<String> = Vec::new();
        keys.extend(self.from.iter().map(|w| format!("FROM {}", q(w))));
        keys.extend(self.to.iter().map(|w| format!("TO {}", q(w))));
        keys.extend(self.subject.iter().map(|w| format!("SUBJECT {}", q(w))));
        keys.extend(self.words.iter().map(|w| format!("TEXT {}", q(w))));
        match self.unread {
            Some(true) => keys.push("UNSEEN".into()),
            Some(false) => keys.push("SEEN".into()),
            None => {}
        }
        match self.starred {
            Some(true) => keys.push("FLAGGED".into()),
            Some(false) => keys.push("UNFLAGGED".into()),
            None => {}
        }
        if keys.is_empty() { "ALL".into() } else { keys.join(" ") }
    }
}

/// A thread's key from its letters' (for a snooze found again).
pub fn thread_key(account: &str, ids: &[String]) -> String {
    format!("{:016x}", fnv(&[&account.to_ascii_lowercase(), &ids.join(" ")]))
}

/// The flags as a summary's.
pub fn flags(seen: bool, flagged: bool) -> Flags {
    Flags { seen, flagged, ..Flags::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Provider;

    fn summary(uid: u32, id: &str, refs: &[&str], from: &str, subject: &str, date: i64, seen: bool) -> Summary {
        Summary {
            uid,
            id: id.into(),
            references: refs.iter().map(|s| s.to_string()).collect(),
            in_reply_to: refs.last().map(|s| s.to_string()).unwrap_or_default(),
            from: Person::new(from.split('@').next().unwrap_or(from), from),
            subject: subject.into(),
            date,
            flags: Flags { seen, ..Flags::default() },
            ..Summary::default()
        }
    }

    fn folder(name: &str, role: Role) -> Folder {
        Folder { name: name.into(), role, ..Folder::default() }
    }

    fn gmail() -> Kept {
        Kept {
            account: Account { provider: Provider::Gmail, address: "ada@example.com".into() },
            reach: None,
            folders: vec![
                (
                    folder("INBOX", Role::Inbox),
                    vec![
                        summary(1, "a1@x", &[], "bob@example.org", "Lunch?", 100, true),
                        summary(2, "a3@x", &["a1@x", "a2@x"], "bob@example.org", "Re: Lunch?", 300, false),
                        summary(3, "b1@x", &[], "news@shop.example", "Sale", 250, false),
                    ],
                ),
                (
                    folder("[Gmail]/All Mail", Role::All),
                    vec![
                        summary(10, "a1@x", &[], "bob@example.org", "Lunch?", 100, true),
                        summary(11, "a2@x", &["a1@x"], "ada@example.com", "Re: Lunch?", 200, true),
                        summary(12, "a3@x", &["a1@x", "a2@x"], "bob@example.org", "Re: Lunch?", 300, false),
                        summary(13, "b1@x", &[], "news@shop.example", "Sale", 250, false),
                        summary(14, "c1@x", &[], "cy@example.net", "Old notes", 50, true),
                    ],
                ),
                (folder("[Gmail]/Sent Mail", Role::Sent), vec![summary(20, "a2@x", &["a1@x"], "ada@example.com", "Re: Lunch?", 200, true)]),
                (folder("[Gmail]/Starred", Role::Virtual), vec![summary(30, "a1@x", &[], "bob@example.org", "Lunch?", 100, true)]),
            ],
        }
    }

    /// One message in three mailboxes is one letter; a reply, what it
    /// answers and the answer to that are one conversation, there or
    /// not in the inbox; its unread counted once; the places show what
    /// they should.
    #[test]
    fn conversations_and_places() {
        let b = Book::new(vec![gmail()], &[], 1000);
        assert_eq!(b.letters.len(), 5, "a1, a2, a3, b1, c1: each once");
        let a1 = b.letter(&key_of("gmail:ada@example.com", "a1@x", "", 0, 0)).unwrap();
        assert_eq!(b.letters[a1].copies.len(), 2, "INBOX and All Mail (Starred is a view)");
        assert_eq!(b.letters[a1].copies[0].folder, 0, "the inbox's copy speaks for it");
        assert_eq!(b.threads.len(), 3);
        let lunch = &b.threads[0];
        assert_eq!((lunch.subject.as_str(), lunch.letters.len(), lunch.unread, lunch.latest), ("Lunch?", 3, 1, 300));
        assert_eq!(b.people(lunch).iter().map(|p| p.shown()).collect::<Vec<_>>(), ["bob", "me"]);
        let inbox = Place::All { of: Gathered::Inboxes };
        assert_eq!(b.list(&inbox).iter().map(|&i| b.threads[i].subject.as_str()).collect::<Vec<_>>(), ["Lunch?", "Sale"]);
        assert_eq!(b.unread(&inbox), 2);
        assert_eq!(b.list(&Place::All { of: Gathered::Archive }).iter().map(|&i| b.threads[i].subject.as_str()).collect::<Vec<_>>(), ["Old notes"]);
        assert_eq!(b.list(&Place::All { of: Gathered::Sent }).len(), 1);
        let folder_inbox = Place::Folder { account: "gmail:ada@example.com".into(), folder: "INBOX".into() };
        assert_eq!(b.unread(&folder_inbox), 2);
        assert_eq!(b.folders_of(0).iter().map(|&f| b.accounts[0].folders[f].shown()).collect::<Vec<_>>(), ["Inbox", "Sent Mail", "All Mail"]);
    }

    /// Two of Gmail's own conversations that share an earlier reference
    /// stay two (Gmail's word on what's one comes first); the trash's,
    /// the junk's and the archive's found when they're what's asked for.
    #[test]
    fn gmail_conversations_and_searches_within() {
        let mut k = gmail();
        let with = |mut s: Summary, thread: u64| {
            s.thread = Some(thread);
            s
        };
        k.folders[0].1 = vec![with(summary(1, "p1@x", &["old@x"], "bob@example.org", "Plans", 100, false), 7), with(summary(2, "q1@x", &["old@x"], "cy@example.net", "Other plans", 110, false), 8)];
        k.folders[1].1 = Vec::new();
        k.folders.push((folder("[Gmail]/Trash", Role::Trash), vec![summary(40, "t1@x", &[], "dee@example.com", "Thrown away", 90, true)]));
        k.folders.push((folder("[Gmail]/Spam", Role::Junk), vec![summary(41, "j1@x", &[], "spam@example.com", "Prize", 95, false)]));
        k.folders.push((folder("Archive", Role::Archive), vec![summary(42, "r1@x", &[], "ed@example.com", "Filed", 80, true)]));
        let b = Book::new(vec![k], &[], 1000);
        let inboxes = Place::All { of: Gathered::Inboxes };
        assert_eq!(b.list(&inboxes).len(), 2, "Gmail's two conversations stay two");
        let found = |q: &str| b.find(&inboxes, &Query::parse(q)).iter().map(|&i| b.threads[i].subject.clone()).collect::<Vec<_>>();
        assert_eq!(found("in:trash"), ["Thrown away"]);
        assert_eq!(found("in:junk"), ["Prize"]);
        assert_eq!(found("in:archive"), ["Filed"]);
        assert!(found("thrown").is_empty(), "everywhere else, the trash left out");
        // (Gmail's archive with no Archive of its own: All Mail less what's
        // in the inbox, the trash or the junk: Neon's review.)
        let mut k = gmail();
        k.folders[1].1 = vec![summary(10, "p1@x", &[], "bob@example.org", "Plans", 100, false), summary(12, "f1@x", &[], "ed@example.com", "Filed away", 80, true)];
        k.folders[0].1 = vec![summary(1, "p1@x", &[], "bob@example.org", "Plans", 100, false)];
        let b = Book::new(vec![k], &[], 1000);
        let found = |q: &str| b.find(&inboxes, &Query::parse(q)).iter().map(|&i| b.threads[i].subject.clone()).collect::<Vec<_>>();
        assert_eq!(found("in:archive"), ["Filed away"], "All Mail's, the inbox's left out");
    }

    /// Two of Gmail's messages with one Message-ID (an import's) are each
    /// keyed by their Gmail ids, whichever mailbox is read first: the
    /// same keys after one moves (it had the plain key read first, and
    /// the other inherited it, and the first's kept body: Astra's and
    /// Neon's reviews).
    #[test]
    fn gmail_duplicates_keep_their_own_keys() {
        let gm = |mut s: Summary, g: u64| {
            s.gm_id = Some(g);
            s
        };
        let mut k = gmail();
        k.folders[0].1 = vec![gm(summary(1, "dup@x", &[], "a@example.com", "Confidential", 100, true), 100)];
        k.folders[1].1 = vec![gm(summary(10, "dup@x", &[], "a@example.com", "Confidential", 100, true), 100), gm(summary(11, "dup@x", &[], "b@example.com", "Public", 110, true), 200)];
        k.folders.push((folder("Receipts", Role::Other), vec![gm(summary(30, "dup@x", &[], "b@example.com", "Public", 110, true), 200)]));
        let id = k.account.id();
        let (a, b) = (key_of(&id, "dup@x\u{1}100", "", 0, 0), key_of(&id, "dup@x\u{1}200", "", 0, 0));
        let subject = |book: &Book, key: &str| book.letter(key).map(|l| book.letters[l].s.subject.clone());
        let first = Book::new(vec![k.clone()], &[], 1000);
        assert_eq!((subject(&first, &a).as_deref(), subject(&first, &b).as_deref()), (Some("Confidential"), Some("Public")));
        assert!(first.letter(&key_of(&id, "dup@x", "INBOX", 0, 1)).is_none(), "neither has the plain key");
        // (The first archived: out of the inbox, Receipts read before All Mail.)
        k.folders[0].1.clear();
        let after = Book::new(vec![k], &[], 1000);
        assert_eq!((subject(&after, &a).as_deref(), subject(&after, &b).as_deref()), (Some("Confidential"), Some("Public")));
    }

    /// A conversation snoozed leaves the inbox until its time, or until
    /// a reply comes after it was snoozed.
    #[test]
    fn snoozed_until_its_time() {
        let snooze = Snooze { account: "gmail:ada@example.com".into(), ids: vec!["b1@x".into()], until: 2000, at: 900, subject: "Sale".into(), reach: None };
        let b = Book::new(vec![gmail()], std::slice::from_ref(&snooze), 1000);
        let inbox = Place::All { of: Gathered::Inboxes };
        assert_eq!(b.list(&inbox).len(), 1, "the sale's gone from the inbox");
        assert_eq!(b.list(&Place::All { of: Gathered::Snoozed }).len(), 1);
        assert_eq!(b.unread(&inbox), 1);
        let later = Book::new(vec![gmail()], std::slice::from_ref(&snooze), 2001);
        assert_eq!(later.list(&inbox).len(), 2, "back at its time");
        // (Snoozed in another saved version of the account: hides nothing
        // of this one's.)
        let other = Snooze { reach: Some("imap.before.example:993:Tls:ada:r1".into()), ..snooze.clone() };
        assert_eq!(Book::new(vec![gmail()], &[other], 1000).list(&inbox).len(), 2, "another version's snooze hid this one's");
        let early = Snooze { at: 200, ..snooze };
        assert_eq!(Book::new(vec![gmail()], &[early], 1000).list(&inbox).len(), 2, "something came since: awake");
    }

    /// A search's words and filters, here and as a server's keys.
    #[test]
    fn a_search() {
        let q = Query::parse("from:Bob \"lunch plans\" is:unread has:attachment in:sent");
        assert_eq!(q.from, ["bob"]);
        assert_eq!(q.words, ["lunch plans"]);
        assert_eq!((q.unread, q.attachment, q.within, q.anywhere), (Some(true), Some(true), Some(Role::Sent), true));
        assert_eq!(q.imap(), "FROM \"bob\" TEXT \"lunch plans\" UNSEEN");
        let b = Book::new(vec![gmail()], &[], 1000);
        let inbox = Place::All { of: Gathered::Inboxes };
        let found = |text: &str| b.find(&inbox, &Query::parse(text)).iter().map(|&i| b.threads[i].subject.clone()).collect::<Vec<_>>();
        assert_eq!(found("lunch"), ["Lunch?"]);
        assert_eq!(found("from:shop"), ["Sale"]);
        assert_eq!(found("notes"), Vec::<String>::new(), "not in the inbox");
        assert_eq!(found("notes in:anywhere"), ["Old notes"]);
        assert!(Query::parse("  ").is_empty());
    }

    /// A reply that says nothing of what it answers joins it by subject;
    /// one with the same words that isn't a reply doesn't.
    #[test]
    fn replies_by_subject() {
        let k = Kept {
            account: Account { provider: Provider::Fastmail, address: "ada@example.org".into() },
            reach: None,
            folders: vec![(
                folder("INBOX", Role::Inbox),
                vec![
                    summary(1, "p1@x", &[], "bob@example.org", "Plans", 100, true),
                    summary(2, "p2@x", &[], "cy@example.net", "RE: plans", 200, false),
                    summary(3, "p3@x", &[], "dee@example.net", "Plans", 300, false),
                ],
            )],
        };
        let b = Book::new(vec![k], &[], 1000);
        assert_eq!(b.threads.iter().map(|t| t.letters.len()).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(base_subject("Re: Fwd: RE: Plans"), "plans");
    }

    /// A draft kept only here is in Drafts: listed (counted), its words
    /// the newest; one the server has isn't listed twice, nor one put
    /// in again.
    #[test]
    fn local_drafts_are_listed() {
        use crate::store::{Draft, OnServer, add_local_drafts};
        let now = 1_794_997_800;
        let mut kept = crate::demo::kept(now);
        let drafts = Place::All { of: Gathered::Drafts };
        let before = Book::new(kept.clone(), &[], now).list(&drafts).len();
        let local = Draft {
            id: "local-1@example.com".into(),
            account: crate::demo::GMAIL_ID.into(),
            to: "Ada <ada@example.org>".into(),
            subject: "Plans".into(),
            text: "Saved on\nthe train.".into(),
            saved: now,
            ..Draft::default()
        };
        let on_server = Draft { id: "server-1@example.com".into(), server: Some(OnServer::default()), ..local.clone() };
        add_local_drafts(&mut kept, &[local.clone(), on_server]);
        let b = Book::new(kept.clone(), &[], now);
        let listed = b.list(&drafts);
        assert_eq!(listed.len(), before + 1, "the local draft listed, the server's not twice");
        let t = listed.iter().map(|&t| &b.threads[t]).find(|t| t.subject == "Plans").expect("listed");
        let newest = b.newest(t);
        assert_eq!((newest.s.id.as_str(), newest.s.snippet.as_str(), newest.s.flags.draft), ("local-1@example.com", "Saved on the train.", true));
        add_local_drafts(&mut kept, &[local]);
        assert_eq!(Book::new(kept, &[], now).list(&drafts).len(), before + 1);
    }
}
