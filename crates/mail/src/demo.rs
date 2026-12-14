//! Mail's demo (`OLO_MAIL_DEMO=1`): two accounts of Ada's, a Gmail one
//! and a Fastmail one, on the stand-ins in the process ([`start`]), or
//! as what's kept of them ([`kept`], for Deskbar's widget and tests),
//! the same mail either way: conversations of several messages, replies
//! sent, attachments (an agenda and exercises as PDFs, photographs as
//! pictures), a newsletter and an order in HTML, a starred dinner with
//! a draft reply, a snoozed invoice, what's archived, in the trash and
//! in the junk. Every count agrees with every other: All Inboxes lists 8
//! conversations, 5 of them unread (3 of Gmail's inbox, 2 of
//! Fastmail's); 2 are starred, 1 is snoozed, 4 have a reply sent, 1 a
//! draft, 3 are archived and 1 is in the trash. Times are from `now`,
//! made for a morning at half past ten.

use crate::{
    Account, Provider,
    compose::{self, Attached, Outgoing},
    imap::Fetched,
    mime::Person,
    standin,
    store::{Folder, Kept, Role, Snooze, Summary},
    sync,
};

pub const GMAIL: &str = "ada@example.com";
pub const FASTMAIL: &str = "ada@example.org";
/// The two accounts' ids ([`Account::id`]): what's kept, and messages'
/// keys, go by these.
pub const GMAIL_ID: &str = "gmail:ada@example.com";
pub const FASTMAIL_ID: &str = "fastmail:ada@example.org";

/// The demo's accounts.
pub fn accounts() -> Vec<Account> {
    vec![Account { provider: Provider::Gmail, address: GMAIL.into() }, Account { provider: Provider::Fastmail, address: FASTMAIL.into() }]
}

/// The demo's servers, in the process.
pub struct Demo {
    pub imap: standin::Server,
    pub smtp: standin::Smtp,
}

/// The mailboxes of each account: name, LIST's flags.
fn boxes(address: &str) -> &'static [(&'static str, &'static str)] {
    if address == GMAIL {
        &[
            ("[Gmail]/All Mail", "\\HasNoChildren \\All"),
            ("[Gmail]/Sent Mail", "\\HasNoChildren \\Sent"),
            ("[Gmail]/Drafts", "\\HasNoChildren \\Drafts"),
            ("[Gmail]/Spam", "\\HasNoChildren \\Junk"),
            ("[Gmail]/Trash", "\\HasNoChildren \\Trash"),
            ("[Gmail]/Starred", "\\HasNoChildren \\Flagged"),
            ("Projects", "\\HasNoChildren"),
            ("Travel", "\\HasNoChildren"),
        ]
    } else {
        &[("Archive", "\\Archive"), ("Sent", "\\Sent"), ("Drafts", "\\Drafts"), ("Junk", "\\Junk"), ("Trash", "\\Trash"), ("Receipts", "")]
    }
}

/// One message of the demo: where it's kept, its flags, its bytes.
struct Put {
    account: &'static str,
    folder: &'static str,
    at: i64,
    flags: &'static [&'static str],
    raw: String,
}

const MIN: i64 = 60;
const HOUR: i64 = 3600;
const DAY: i64 = 86_400;

/// A plain message (with its attachments).
#[allow(clippy::too_many_arguments)]
fn plain(id: &str, from: (&str, &str), to: &[(&str, &str)], subject: &str, refs: &[&str], at: i64, text: &str, files: Vec<Attached>) -> String {
    let o = Outgoing {
        from: Person::new(from.0, from.1),
        to: to.iter().map(|(n, a)| Person::new(*n, *a)).collect(),
        cc: Vec::new(),
        bcc: Vec::new(),
        subject: subject.into(),
        text: text.into(),
        in_reply_to: refs.last().map(|r| r.to_string()).unwrap_or_default(),
        references: refs.iter().map(|r| r.to_string()).collect(),
        attachments: files,
        id: id.into(),
        date: at,
        zone: 0,
    };
    String::from_utf8_lossy(&compose::message(&o)).into_owned()
}

/// A message in two forms, its plain words and its HTML.
fn html(id: &str, from: (&str, &str), to: &str, subject: &str, at: i64, text: &str, html: &str) -> String {
    let p = |s: &str| compose::quoted_printable(s);
    format!(
        "Date: {}\r\nFrom: {}\r\nTo: {to}\r\nSubject: {}\r\nMessage-ID: <{id}>\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n--alt\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{}\r\n--alt\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: quoted-printable\r\n\r\n{}\r\n--alt--\r\n",
        compose::date_header(at, 0),
        compose::person_header(&Person::new(from.0, from.1)),
        compose::header_words(subject),
        p(text),
        p(html)
    )
}

/// A picture to attach: a lake at dawn (a sky, a far shore, water), made
/// here as a PNG of its own (stored, not squeezed: there's no encoder in
/// the engine, and it's small).
pub fn picture(w: u32, h: u32, warm: bool) -> Vec<u8> {
    let pixel = |x: u32, y: u32| -> [u8; 3] {
        let fy = y as f32 / h as f32;
        let shore = 0.52 + 0.05 * ((x as f32 / w as f32) * 6.0).sin();
        let mix = |a: [f32; 3], b: [f32; 3], t: f32| [0, 1, 2].map(|i| (a[i] + (b[i] - a[i]) * t.clamp(0.0, 1.0)) as u8);
        if fy < shore - 0.04 {
            let (top, low) = if warm { ([92.0, 120.0, 190.0], [250.0, 196.0, 150.0]) } else { ([70.0, 130.0, 200.0], [190.0, 220.0, 240.0]) };
            mix(top, low, fy / (shore - 0.04))
        } else if fy < shore {
            [52, 82, 60]
        } else {
            let (near, far) = if warm { ([40.0, 60.0, 110.0], [150.0, 140.0, 160.0]) } else { ([30.0, 70.0, 120.0], [110.0, 160.0, 200.0]) };
            mix(far, near, (fy - shore) / (1.0 - shore))
        }
    };
    let mut raw = Vec::with_capacity(((w * 3 + 1) * h) as usize);
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            raw.extend(pixel(x, y));
        }
    }
    let crc = |bytes: &[u8]| -> u32 {
        let mut c = 0xffff_ffffu32;
        for &b in bytes {
            c ^= u32::from(b);
            for _ in 0..8 {
                c = if c & 1 == 1 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    };
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65_521;
        b = (b + a) % 65_521;
    }
    let mut z = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, block) in blocks.iter().enumerate() {
        z.push(u8::from(i + 1 == blocks.len()));
        let len = block.len() as u16;
        z.extend(len.to_le_bytes());
        z.extend((!len).to_le_bytes());
        z.extend_from_slice(block);
    }
    z.extend((b << 16 | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend((data.len() as u32).to_be_bytes());
        let mut body = kind.to_vec();
        body.extend_from_slice(data);
        out.extend_from_slice(&body);
        out.extend(crc(&body).to_be_bytes());
    };
    let mut head = Vec::new();
    head.extend(w.to_be_bytes());
    head.extend(h.to_be_bytes());
    head.extend([8, 2, 0, 0, 0]);
    chunk(b"IHDR", &head);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

/// A page to attach: a PDF of a title and lines (Helvetica).
pub fn document(title: &str, lines: &[&str]) -> Vec<u8> {
    let esc = |s: &str| s.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
    let mut content = format!("BT /F1 22 Tf 72 712 Td ({}) Tj /F1 12 Tf", esc(title));
    for (i, l) in lines.iter().enumerate() {
        content.push_str(&format!(" 0 {} Td ({}) Tj", if i == 0 { -40 } else { -20 }, esc(l)));
    }
    content.push_str(" ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_owned(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut at = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        at.push(out.len());
        out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
    }
    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1));
    for a in at {
        out.push_str(&format!("{a:010} 00000 n \n"));
    }
    out.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1));
    out.into_bytes()
}

const ADA_G: (&str, &str) = ("Ada Lovelace", GMAIL);
const ADA_F: (&str, &str) = ("Ada Lovelace", FASTMAIL);
const CHARLES: (&str, &str) = ("Charles Babbage", "charles@engine.example");
const MARY: (&str, &str) = ("Mary Somerville", "mary@somerville.example");
const GRACE: (&str, &str) = ("Grace Hopper", "grace@harbor.example");
const AUGUSTUS: (&str, &str) = ("Augustus De Morgan", "augustus@logic.example");

/// Every message of the demo, as of `now`.
fn messages(now: i64) -> Vec<Put> {
    let g = |folder: &'static str, at: i64, flags: &'static [&'static str], raw: String| Put { account: GMAIL, folder, at, flags, raw };
    let f = |folder: &'static str, at: i64, flags: &'static [&'static str], raw: String| Put { account: FASTMAIL, folder, at, flags, raw };
    let seen: &'static [&'static str] = &["\\Seen"];
    let unseen: &'static [&'static str] = &[];
    let review = ["review-1@engine.example", "review-2@example.com"];
    let (r1, r2, r3) = (now - 18 * HOUR - 25 * MIN, now - 17 * HOUR - 10 * MIN, now - 49 * MIN);
    let agenda = document(
        "Design review: Thursday 2 PM",
        &["1. The store, and the mill: where each figure goes", "2. Bernoulli numbers: the table of operations", "3. Punched cards: how many we need", "4. What's left before the demonstration"],
    );
    let order_html = "<html><head><style>.btn{background:#1a73e8}</style></head><body><div style=\"display:none\">Your books are on their way &zwnj;&zwnj;</div><h2>Your order has shipped</h2><p>Hello Ada,</p><p>Good news: <b>2 books</b> from order <b>#48213</b> are on their way, and should arrive on <b>Friday, November 20</b>.</p><ul><li>A Treatise on the Theory of Equations</li><li>Elements of Algebra, second edition</li></ul><p><a href=\"https://acme-books.example/track/48213\" class=\"btn\">Track your parcel</a></p><p style=\"color:#777\">Acme Books · 12 Strand, London</p><img src=\"https://acme-books.example/open.gif\" width=\"1\" height=\"1\"></body></html>";
    let news_html = "<html><body><h1>November at the Analytical Society</h1><p>This month: a lecture on the calculus of finite differences, the library's new reading room, and the winter dinner.</p><h3>Lectures</h3><ul><li><b>Tuesday 24:</b> Finite differences, with worked tables</li><li><b>Thursday 26:</b> Machines that weave patterns</li></ul><h3>The winter dinner</h3><p>Tickets are open to members until December 1. <a href=\"https://analytical-society.example/dinner\">Reserve a seat</a>.</p><hr><p>You're getting this because you're a member. <a href=\"https://analytical-society.example/unsubscribe\">Unsubscribe</a>.</p></body></html>";
    let lake = || {
        vec![
            Attached { name: "Lake at dawn.png".into(), kind: "image/png".into(), bytes: picture(320, 200, true) },
            Attached { name: "The boathouse.png".into(), kind: "image/png".into(), bytes: picture(320, 200, false) },
        ]
    };
    vec![
        // Gmail: a design review, three messages, the last unread.
        g(
            "INBOX",
            r1,
            seen,
            plain(
                review[0],
                CHARLES,
                &[ADA_G],
                "Design review on Thursday",
                &[],
                r1,
                "Ada,\n\nCould we move the review to Thursday at 2? The small room is free then, and Mary can join us.\n\nI've attached the agenda.\n\nCharles",
                vec![Attached { name: "Review agenda.pdf".into(), kind: "application/pdf".into(), bytes: agenda }],
            ),
        ),
        g(
            "[Gmail]/Sent Mail",
            r2,
            seen,
            plain(
                review[1],
                ADA_G,
                &[CHARLES],
                "Re: Design review on Thursday",
                &review[..1],
                r2,
                "Thursday at 2 works well. I'll bring the notes on the Bernoulli numbers, and the table of operations.\n\nAda\n\nOn Tuesday, Charles Babbage wrote:\n> Could we move the review to Thursday at 2?",
                vec![],
            ),
        ),
        g(
            "INBOX",
            r3,
            unseen,
            plain(
                "review-3@engine.example",
                CHARLES,
                &[ADA_G],
                "Re: Design review on Thursday",
                &review,
                r3,
                "Wonderful. I've booked the small room for two hours.\n\nCould you send the latest diagrams beforehand? I'd like to have them printed for everyone.\n\nCharles",
                vec![],
            ),
        ),
        // An order, in HTML, unread.
        g(
            "INBOX",
            now - 2 * HOUR - 15 * MIN,
            unseen,
            html(
                "order-48213@acme-books.example",
                ("Acme Books", "orders@acme-books.example"),
                GMAIL,
                "Your order has shipped",
                now - 2 * HOUR - 15 * MIN,
                "Your order has shipped. 2 books from order #48213 should arrive on Friday, November 20. Track your parcel: https://acme-books.example/track/48213",
                order_html,
            ),
        ),
        // A dinner, starred, with a draft reply.
        g(
            "INBOX",
            now - 15 * HOUR - 28 * MIN,
            &["\\Seen", "\\Flagged"],
            plain(
                "dinner-1@somerville.example",
                MARY,
                &[ADA_G],
                "Dinner on Saturday?",
                &[],
                now - 15 * HOUR - 28 * MIN,
                "Dear Ada,\n\nWould you and William come to dinner on Saturday at seven? My daughters would love to hear about the engine.\n\nWith love,\nMary",
                vec![],
            ),
        ),
        g(
            "[Gmail]/Drafts",
            now - 14 * HOUR,
            &["\\Seen", "\\Draft"],
            plain("dinner-2@example.com", ADA_G, &[MARY], "Re: Dinner on Saturday?", &["dinner-1@somerville.example"], now - 14 * HOUR, "Dear Mary,\n\nWe'd be delighted. Shall I bring", vec![]),
        ),
        // Photographs, read.
        g(
            "INBOX",
            now - 44 * HOUR,
            seen,
            plain(
                "lake-1@harbor.example",
                GRACE,
                &[ADA_G],
                "Photos from the lake",
                &[],
                now - 44 * HOUR,
                "Ada, here are two from Sunday morning, before the fog lifted. The boathouse one is my favourite.\n\nGrace",
                lake(),
            ),
        ),
        // A newsletter, unread.
        g(
            "INBOX",
            now - 2 * DAY - 3 * HOUR,
            unseen,
            html(
                "november@analytical-society.example",
                ("The Analytical Society", "news@analytical-society.example"),
                GMAIL,
                "November at the Analytical Society",
                now - 2 * DAY - 3 * HOUR,
                "This month: a lecture on the calculus of finite differences, the library's new reading room, and the winter dinner.",
                news_html,
            ),
        ),
        // An invoice, snoozed until tomorrow.
        g(
            "INBOX",
            now - 3 * DAY,
            seen,
            plain(
                "invoice-4821@studio-rent.example",
                ("Studio Rent", "billing@studio-rent.example"),
                &[ADA_G],
                "Invoice 4821 for December",
                &[],
                now - 3 * DAY,
                "Hello,\n\nYour invoice for December's studio rent is attached. It's due on December 1.\n\nStudio Rent",
                vec![Attached { name: "Invoice 4821.pdf".into(), kind: "application/pdf".into(), bytes: document("Invoice 4821", &["December studio rent: 180.00", "Due: December 1"]) }],
            ),
        ),
        // Archived: a booking (All Mail and its label only).
        g(
            "Travel",
            now - 5 * DAY,
            seen,
            plain(
                "booking-77@northern-air.example",
                ("Northern Air", "bookings@northern-air.example"),
                &[ADA_G],
                "Your flight to Edinburgh is booked",
                &[],
                now - 5 * DAY,
                "Your booking is confirmed: London to Edinburgh, Friday December 4 at 8:40 AM, seat 12A. Your boarding pass is attached.",
                vec![Attached {
                    name: "Boarding pass.pdf".into(),
                    kind: "application/pdf".into(),
                    bytes: document("Boarding pass", &["London to Edinburgh", "Friday December 4, 8:40 AM", "Seat 12A"]),
                }],
            ),
        ),
        // Archived: notes on the engine, a reply sent and its answer.
        g(
            "[Gmail]/Sent Mail",
            now - 6 * DAY - 2 * HOUR,
            seen,
            plain(
                "notes-1@example.com",
                ADA_G,
                &[CHARLES],
                "Notes on the engine",
                &[],
                now - 6 * DAY - 2 * HOUR,
                "Charles,\n\nMy notes on Menabrea's paper are longer than the paper itself. Note G has the table for the Bernoulli numbers.\n\nAda",
                vec![],
            ),
        ),
        g(
            "Projects",
            now - 6 * DAY,
            seen,
            plain(
                "notes-2@engine.example",
                CHARLES,
                &[ADA_G],
                "Re: Notes on the engine",
                &["notes-1@example.com"],
                now - 6 * DAY,
                "They're remarkable. Note G especially: I'd like to show it to the Society.\n\nCharles",
                vec![],
            ),
        ),
        // In the trash, and in the junk.
        g(
            "[Gmail]/Trash",
            now - 4 * DAY,
            seen,
            plain("digest-9@pins.example", ("Pinboard Digest", "digest@pins.example"), &[ADA_G], "Your weekly digest", &[], now - 4 * DAY, "12 new pins this week.", vec![]),
        ),
        g("[Gmail]/Spam", now - DAY, unseen, plain("win@prize.example", ("Prize Desk", "win@prize.example"), &[ADA_G], "You have won!!!", &[], now - DAY, "Claim your prize now.", vec![])),
        // Fastmail: exercises, unread, with a PDF.
        f(
            "INBOX",
            now - 3 * HOUR,
            unseen,
            plain(
                "set-12@logic.example",
                AUGUSTUS,
                &[ADA_F],
                "Exercises for next week",
                &[],
                now - 3 * HOUR,
                "Dear Lady Lovelace,\n\nHere is the twelfth set: series, and their convergence. Take your time with the fourth.\n\nA. De Morgan",
                vec![Attached {
                    name: "Exercises 12.pdf".into(),
                    kind: "application/pdf".into(),
                    bytes: document(
                        "Exercises, set 12",
                        &["1. Sum the series 1 + 1/2 + 1/4 + ...", "2. Does 1 - 1/2 + 1/3 - ... converge?", "3. Find the limit of (1 + 1/n)^n", "4. A series of your own that diverges slowly"],
                    ),
                }],
            ),
        ),
        // A club, unread.
        f(
            "INBOX",
            now - 22 * HOUR - 20 * MIN,
            unseen,
            plain(
                "planting@garden.example",
                ("Hampstead Garden Club", "club@garden.example"),
                &[ADA_F],
                "Planting on Saturday morning",
                &[],
                now - 22 * HOUR - 20 * MIN,
                "We'll be planting the spring bulbs on Saturday from nine. Gloves and tea provided.",
                vec![],
            ),
        ),
        // A translation, a reply sent and its answer, starred.
        f(
            "Sent",
            now - 3 * DAY - 4 * HOUR,
            seen,
            plain(
                "menabrea-1@example.org",
                ADA_F,
                &[CHARLES],
                "Translating Menabrea",
                &[],
                now - 3 * DAY - 4 * HOUR,
                "Charles,\n\nThe translation is done. I've added notes, A to G, at the end.\n\nAda",
                vec![],
            ),
        ),
        f(
            "INBOX",
            now - 3 * DAY,
            &["\\Seen", "\\Flagged"],
            plain(
                "menabrea-2@engine.example",
                CHARLES,
                &[ADA_F],
                "Re: Translating Menabrea",
                &["menabrea-1@example.org"],
                now - 3 * DAY,
                "The notes are the best part. Taylor's will print them in the Scientific Memoirs.\n\nCharles",
                vec![],
            ),
        ),
        // Filed, archived, sent, junk.
        f(
            "Receipts",
            now - 4 * DAY,
            seen,
            plain(
                "receipt-2207@paperline.example",
                ("Paperline", "receipts@paperline.example"),
                &[ADA_F],
                "Your Paperline receipt",
                &[],
                now - 4 * DAY,
                "Thank you for your order: 2 reams of ruled paper, 6.40.",
                vec![],
            ),
        ),
        f(
            "Archive",
            now - 8 * DAY,
            seen,
            plain(
                "travel-3@engines-institute.example",
                ("Institute of Engines", "events@engines-institute.example"),
                &[ADA_F],
                "Conference travel",
                &[],
                now - 8 * DAY,
                "Your rooms for the conference are booked at the Crown, two nights.",
                vec![],
            ),
        ),
        f(
            "Sent",
            now - 6 * DAY,
            seen,
            plain(
                "answers-11@example.org",
                ADA_F,
                &[AUGUSTUS],
                "My answers to set 11",
                &[],
                now - 6 * DAY,
                "Dear Mr De Morgan,\n\nMy answers to the eleventh set. The third gave me the most trouble.\n\nA. A. Lovelace",
                vec![],
            ),
        ),
        f("Junk", now - 2 * DAY, seen, plain("deal@cheap.example", ("Deals", "deal@cheap.example"), &[ADA_F], "Lowest prices ever", &[], now - 2 * DAY, "Buy now.", vec![])),
    ]
}

/// The demo's stand-ins, started and filled as of `now`; this process's
/// mail goes to them from then on.
pub fn start(now: i64) -> Demo {
    let imap = standin::Server::start(Vec::new());
    fill(&imap, now);
    let smtp = standin::Smtp::start_with(Some(imap.clone()));
    crate::use_standins(imap.address(), smtp.address());
    Demo { imap, smtp }
}

/// The demo's accounts and mail put on `imap`.
pub fn fill(imap: &standin::Server, now: i64) {
    for a in accounts() {
        imap.account(&a.address, a.provider == Provider::Gmail);
        for (name, flags) in boxes(&a.address) {
            imap.mailbox_of(&a.address, name, flags);
        }
    }
    for p in messages(now) {
        imap.put_of(p.account, p.folder, p.at.max(0) as u64, &p.raw, p.flags);
    }
}

/// The conversations snoozed (the invoice, until tomorrow at nine).
pub fn snoozed(now: i64) -> Vec<Snooze> {
    vec![Snooze {
        account: GMAIL_ID.into(),
        ids: vec!["invoice-4821@studio-rent.example".into()],
        until: now + 22 * HOUR + 30 * MIN,
        at: now - 2 * DAY,
        subject: "Invoice 4821 for December".into(),
        reach: None,
    }]
}

/// What a sync of the demo keeps, made here without one (each message
/// read as a sync reads it).
pub fn kept(now: i64) -> Vec<Kept> {
    let all = messages(now);
    accounts()
        .into_iter()
        .map(|a| {
            let gmail = a.provider == Provider::Gmail;
            let mut folders: Vec<(Folder, Vec<Summary>)> = std::iter::once(("INBOX", ""))
                .chain(boxes(&a.address).iter().copied())
                .map(|(name, flags)| {
                    let listed: Vec<String> = flags.split_whitespace().map(str::to_owned).collect();
                    (Folder { name: name.into(), role: Role::of(name, &listed), delimiter: Some('/'), validity: 1, uid_next: 1, exists: 0 }, Vec::new())
                })
                .collect();
            let mut add = |name: &str, p: &Put| {
                let Some((f, list)) = folders.iter_mut().find(|(f, _)| f.name == name) else { return };
                // (Gmail's own ids, as its stand-in says them: X-GM-EXT-1.)
                let (thread, gm_id) = if gmail { crate::standin::gmail_ids(&p.raw) } else { (0, 0) };
                let fetched = Fetched {
                    uid: f.uid_next,
                    flags: Some(p.flags.iter().map(|s| s.to_string()).collect()),
                    internal: Some(p.at.max(0) as u64),
                    size: Some(p.raw.len() as u32),
                    body: Some(p.raw.as_bytes().to_vec()),
                    thread: gmail.then_some(thread),
                    gm_id: gmail.then_some(gm_id),
                    ..Fetched::default()
                };
                f.uid_next += 1;
                f.exists += 1;
                list.push(sync::summary_of(&Fetched { body: fetched.body.as_ref().map(|b| b[..b.len().min(crate::imap::SUMMARY_BYTES)].to_vec()), ..fetched }));
            };
            for p in all.iter().filter(|p| p.account == a.address) {
                add(p.folder, p);
                // (Gmail keeps each in All Mail too, the trash's and the
                // spam's aside.)
                if gmail && !matches!(p.folder, "[Gmail]/Trash" | "[Gmail]/Spam" | "[Gmail]/All Mail") {
                    add("[Gmail]/All Mail", p);
                }
            }
            // (Gmail's Starred: a view, never kept.)
            folders.retain(|(f, _)| f.role != Role::Virtual);
            Kept { account: a, folders, reach: None }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::book::{Book, Gathered, Place};

    /// The demo's counts agree with each other, and with what its
    /// header says.
    #[test]
    fn the_demo_adds_up() {
        let now = 1_795_516_200;
        let b = Book::new(kept(now), &snoozed(now), now);
        let count = |of: Gathered| b.list(&Place::All { of }).len();
        assert_eq!(count(Gathered::Inboxes), 8);
        assert_eq!(b.unread(&Place::All { of: Gathered::Inboxes }), 5);
        let inbox = |a: &str| Place::Folder { account: a.into(), folder: "INBOX".into() };
        assert_eq!((b.unread(&inbox(GMAIL_ID)), b.unread(&inbox(FASTMAIL_ID))), (3, 2));
        assert_eq!((accounts()[0].id(), accounts()[1].id()), (GMAIL_ID.to_owned(), FASTMAIL_ID.to_owned()));
        assert_eq!(count(Gathered::Unread), 5, "the junk's unread isn't");
        assert_eq!((count(Gathered::Starred), count(Gathered::Snoozed), count(Gathered::Sent), count(Gathered::Drafts), count(Gathered::Archive), count(Gathered::Trash)), (2, 1, 4, 1, 3, 1));
        let review = &b.threads[b.list(&Place::All { of: Gathered::Inboxes })[0]];
        assert_eq!((review.subject.as_str(), review.letters.len(), review.unread, review.attachments), ("Design review on Thursday", 3, 1, true));
        // Its attachments are what a sync would read (the first of two
        // pictures, in a summary's first bytes; both, read whole).
        let photos = b.threads.iter().find(|t| t.subject == "Photos from the lake").unwrap();
        assert!(b.letters[photos.letters[0]].s.attachments >= 1 && photos.attachments);
        let lake = messages(now).into_iter().find(|p| p.raw.contains("Photos from the lake")).unwrap();
        assert_eq!(crate::mime::read(lake.raw.as_bytes()).attachments.len(), 2);
        let raw = &messages(now)[0].raw;
        let m = crate::mime::read(raw.as_bytes());
        let (kind, pdf) = crate::mime::part(raw.as_bytes(), &m.attachments[0].part).unwrap();
        assert_eq!(kind, "application/pdf");
        assert!(pdf.starts_with(b"%PDF-1.4") && pdf.ends_with(b"%%EOF\n"));
        let png = picture(8, 4, true);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
