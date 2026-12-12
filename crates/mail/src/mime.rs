//! A mail message's sender, subject and words, from its bytes: headers
//! unfolded (RFC 5322), encoded words decoded (RFC 2047), multipart
//! walked, quoted-printable and base64 undone (RFC 2045), charsets by
//! encoding_rs, and an HTML part made words (its tags, styles, scripts and
//! hidden preheader characters left out, its blocks lines). Enough to look
//! for a one-time code in; attachments and forwarded messages are passed
//! over.

use base64::Engine as _;

/// What a message says, as words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message {
    /// Who it's from: the name it gives ("Acme"), else its address.
    pub from: String,
    /// The address it's from, lower case.
    pub address: String,
    pub subject: String,
    /// Its words: its plain text part, else (none, or one with no digit
    /// in it: "view this in a browser") its HTML part's.
    pub text: String,
    /// Its links (those of its HTML part, where a button's address is
    /// and nowhere else; else the addresses written out in its plain
    /// text): what each is shown as, and where it goes. Only `https`.
    pub links: Vec<Link>,
    /// Its Message-ID, without its brackets, if it has one: the same
    /// message, found in two mailboxes (Gmail's inbox and All Mail), is
    /// one.
    pub id: String,
}

/// A link in a message: the words it's shown as ("Sign in"), and where
/// it goes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Link {
    pub text: String,
    pub url: String,
}

/// The most links kept of a message.
const MOST_LINKS: usize = 200;

/// The deepest multipart nesting followed.
const DEEPEST: usize = 8;

/// Every header this module reads from a message or part. Kept as one
/// list so IMAP's `BODY.PEEK[HEADER.FIELDS (...)]` asks for every header
/// `read_parts` and `kind_of_headers` look up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Header {
    From,
    To,
    Cc,
    Bcc,
    ReplyTo,
    Subject,
    Date,
    MessageId,
    InReplyTo,
    References,
    ContentType,
    ContentTransferEncoding,
    ContentDisposition,
    ContentId,
}

impl Header {
    /// Every header this module reads, in wire order.
    pub const ALL: &'static [Header] = &[
        Header::From,
        Header::To,
        Header::Cc,
        Header::Bcc,
        Header::ReplyTo,
        Header::Subject,
        Header::Date,
        Header::MessageId,
        Header::InReplyTo,
        Header::References,
        Header::ContentType,
        Header::ContentTransferEncoding,
        Header::ContentDisposition,
        Header::ContentId,
    ];

    /// Its canonical RFC 5322 field name, for IMAP `HEADER.FIELDS`.
    pub const fn wire_name(self) -> &'static str {
        match self {
            Header::From => "From",
            Header::To => "To",
            Header::Cc => "Cc",
            Header::Bcc => "Bcc",
            Header::ReplyTo => "Reply-To",
            Header::Subject => "Subject",
            Header::Date => "Date",
            Header::MessageId => "Message-ID",
            Header::InReplyTo => "In-Reply-To",
            Header::References => "References",
            Header::ContentType => "Content-Type",
            Header::ContentTransferEncoding => "Content-Transfer-Encoding",
            Header::ContentDisposition => "Content-Disposition",
            Header::ContentId => "Content-ID",
        }
    }

    /// Its lowercase name, for matching parsed header lines.
    pub const fn lower_name(self) -> &'static str {
        match self {
            Header::From => "from",
            Header::To => "to",
            Header::Cc => "cc",
            Header::Bcc => "bcc",
            Header::ReplyTo => "reply-to",
            Header::Subject => "subject",
            Header::Date => "date",
            Header::MessageId => "message-id",
            Header::InReplyTo => "in-reply-to",
            Header::References => "references",
            Header::ContentType => "content-type",
            Header::ContentTransferEncoding => "content-transfer-encoding",
            Header::ContentDisposition => "content-disposition",
            Header::ContentId => "content-id",
        }
    }
}

/// The space-separated header names IMAP fetches for a summary.
pub fn summary_header_fields() -> String {
    Header::ALL.iter().map(|h| h.wire_name()).collect::<Vec<_>>().join(" ")
}

/// The message in `raw` (as much of it as there is: a message cut short
/// gives what it has).
pub fn parse(raw: &[u8]) -> Message {
    let (head, body) = split(raw);
    let headers = Headers::parse(head);
    let (name, address) = mailbox(&decode_words(headers.get(Header::From).unwrap_or_default()));
    let subject = squeeze(&decode_words(headers.get(Header::Subject).unwrap_or_default()));
    let id = headers.get(Header::MessageId).unwrap_or_default().trim().trim_start_matches('<').trim_end_matches('>').trim().to_owned();
    let mut parts = Parts::default();
    walk(&headers, body, &mut parts, 0);
    let plain = parts.plain.unwrap_or_default();
    let mut links = parts.html.as_deref().map(html_links).unwrap_or_default();
    if links.is_empty() {
        links = plain_links(&plain);
    }
    let text = if plain.chars().any(|c| c.is_ascii_digit()) || parts.html.is_none() { plain } else { html_text(&parts.html.unwrap_or_default()) };
    Message { from: if name.is_empty() { address.clone() } else { name }, address, subject, text: text.trim().to_owned(), links, id }
}

/// An HTML part's links: each `<a href>` that goes to an `https`
/// address, with the words it's shown as (an image's alt text among
/// them: a button drawn as a picture).
pub fn html_links(html: &str) -> Vec<Link> {
    // (Lower case of the same length: ASCII's only.)
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(i) = lower[at..].find("<a") {
        let start = at + i;
        if !lower.as_bytes().get(start + 2).is_some_and(u8::is_ascii_whitespace) {
            at = start + 2;
            continue;
        }
        let close = tag_end(html.as_bytes(), start);
        let tag = tag_inside(html, start, close);
        let end = lower[close..].find("</a").map_or(html.len(), |e| close + e);
        if let Some(href) = attribute(tag, "href") {
            let url = entities(href.trim());
            if url.starts_with("https://") && !url.contains(char::is_whitespace) {
                out.push(Link { text: html_text(&html[close..end]).split_whitespace().collect::<Vec<_>>().join(" "), url });
                if out.len() == MOST_LINKS {
                    break;
                }
            }
        }
        at = end.max(start + 2);
    }
    out
}

/// The `https` addresses written out in a plain text part, each with
/// the rest of its line as what it's shown as.
fn plain_links(text: &str) -> Vec<Link> {
    let mut out = Vec::new();
    for line in text.lines() {
        for word in line.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')' | '[' | ']' | '"')) {
            if word.starts_with("https://") && word.len() > 12 && out.len() < MOST_LINKS {
                let url = word.trim_end_matches(['.', ',', ';']).to_owned();
                let shown: Vec<&str> = line.split_whitespace().filter(|w| !w.contains("://")).collect();
                out.push(Link { text: shown.join(" "), url });
            }
        }
    }
    out
}

/// The text parts found, the first of each kind.
#[derive(Default)]
struct Parts {
    plain: Option<String>,
    html: Option<String>,
}

/// A message's (or a part's) headers and its body, at the first empty
/// line.
fn split(raw: &[u8]) -> (&[u8], &[u8]) {
    let mut i = 0;
    while i < raw.len() {
        let end = raw[i..].iter().position(|&b| b == b'\n').map_or(raw.len(), |p| i + p);
        let line = &raw[i..end];
        if line.is_empty() || line == b"\r" {
            return (&raw[..i], raw.get(end + 1..).unwrap_or_default());
        }
        i = end + 1;
    }
    (raw, &[])
}

/// Headers, unfolded, their names lower case.
struct Headers(Vec<(String, String)>);

impl Headers {
    fn parse(head: &[u8]) -> Headers {
        let text = String::from_utf8_lossy(head);
        let mut out: Vec<(String, String)> = Vec::new();
        for line in text.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.starts_with([' ', '\t']) {
                if let Some((_, v)) = out.last_mut() {
                    v.push_str(line);
                }
            } else if let Some((name, value)) = line.split_once(':') {
                out.push((name.trim().to_ascii_lowercase(), value.trim_start().to_owned()));
            }
        }
        Headers(out)
    }

    fn get(&self, name: Header) -> Option<&str> {
        let lower = name.lower_name();
        self.0.iter().find(|(n, _)| n == lower).map(|(_, v)| v.as_str())
    }
}

/// A header's value and its parameters (`text/html; charset="utf-8"`):
/// the value lower case, each parameter's name lower case.
fn value_and_params(header: &str) -> (String, Vec<(String, String)>) {
    let mut params = Vec::new();
    let mut chars = header.char_indices().peekable();
    // The value, up to the first `;` not in quotes.
    let mut end = header.len();
    let mut quoted = false;
    for (i, c) in chars.by_ref() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let value = header[..end].trim().to_ascii_lowercase();
    let mut rest = header.get(end + 1..).unwrap_or_default();
    while !rest.trim().is_empty() {
        let Some(eq) = rest.find('=') else { break };
        let name = rest[..eq].trim().trim_start_matches(';').trim().to_ascii_lowercase();
        let after = rest[eq + 1..].trim_start();
        let (val, next) = if let Some(q) = after.strip_prefix('"') {
            let mut v = String::new();
            let mut escaped = false;
            let mut stop = q.len();
            for (i, c) in q.char_indices() {
                if escaped {
                    v.push(c);
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    stop = i + 1;
                    break;
                } else {
                    v.push(c);
                }
            }
            let next = q.get(stop..).unwrap_or_default();
            (v, next.find(';').map_or("", |s| &next[s + 1..]))
        } else {
            let stop = after.find(';').unwrap_or(after.len());
            (after[..stop].trim().to_owned(), after.get(stop + 1..).unwrap_or_default())
        };
        if !name.is_empty() {
            params.push((name, val));
        }
        rest = next;
    }
    (value, params)
}

fn param<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params.iter().find(|(n, _)| n == name || n.strip_suffix('*') == Some(name) || n.strip_suffix("*0") == Some(name)).map(|(_, v)| v.as_str())
}

/// Walk a part: a text one kept (the first plain, the first HTML), a
/// multipart one's parts walked in turn.
fn walk(headers: &Headers, body: &[u8], parts: &mut Parts, depth: usize) {
    let (kind, params) = value_and_params(headers.get(Header::ContentType).unwrap_or("text/plain"));
    let (disposition, _) = value_and_params(headers.get(Header::ContentDisposition).unwrap_or_default());
    if disposition == "attachment" {
        return;
    }
    if let Some(sub) = kind.strip_prefix("multipart/") {
        let _ = sub;
        let Some(boundary) = param(&params, "boundary") else { return };
        if depth >= DEEPEST {
            return;
        }
        for part in multipart(body, boundary) {
            let (head, body) = split(part);
            walk(&Headers::parse(head), body, parts, depth + 1);
        }
        return;
    }
    let is_plain = kind == "text/plain" || kind.is_empty();
    let is_html = kind == "text/html";
    if !(is_plain && parts.plain.is_none() || is_html && parts.html.is_none()) {
        return;
    }
    let (encoding, _) = value_and_params(headers.get(Header::ContentTransferEncoding).unwrap_or("7bit"));
    let bytes = match encoding.as_str() {
        "base64" => base64(body),
        "quoted-printable" => quoted_printable(body),
        _ => body.to_vec(),
    };
    let text = decode(&bytes, param(&params, "charset").unwrap_or("utf-8"));
    if is_plain {
        parts.plain = Some(text);
    } else {
        parts.html = Some(text);
    }
}

/// The parts of a multipart body, between its boundaries.
fn multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let open = format!("--{boundary}");
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    let mut i = 0;
    while i < body.len() {
        let end = body[i..].iter().position(|&b| b == b'\n').map_or(body.len(), |p| i + p);
        let line = &body[i..end];
        let trimmed = line.strip_suffix(b"\r").unwrap_or(line);
        let trimmed = trimmed.trim_ascii_end();
        if trimmed.starts_with(open.as_bytes()) {
            let after = &trimmed[open.len()..];
            if after.is_empty() || after == b"--" {
                if let Some(s) = start {
                    // (The line break before a boundary is the boundary's.)
                    let mut e = i.saturating_sub(1).max(s);
                    if e > s && body[e - 1] == b'\r' {
                        e -= 1;
                    }
                    out.push(&body[s..e]);
                }
                if after == b"--" {
                    return out;
                }
                start = Some((end + 1).min(body.len()));
            }
        }
        i = end + 1;
    }
    // (Cut short: what there is of the last part.)
    if let Some(s) = start
        && s < body.len()
    {
        out.push(&body[s..]);
    }
    out
}

/// Base64's bytes, whatever lines and padding it has.
fn base64(body: &[u8]) -> Vec<u8> {
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    const LENIENT: GeneralPurpose =
        GeneralPurpose::new(&base64::alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true));
    let clean: Vec<u8> = body.iter().copied().filter(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/').collect();
    // (A length no base64 has: its last odd character left out.)
    let usable = clean.len() - if clean.len() % 4 == 1 { 1 } else { 0 };
    LENIENT.decode(&clean[..usable]).unwrap_or_default()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Quoted-printable's bytes: `=XX` a byte, `=` at a line's end no break.
fn quoted_printable(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut i = 0;
    while i < body.len() {
        let b = body[i];
        if b == b'=' {
            if let (Some(h), Some(l)) = (body.get(i + 1).copied().and_then(hex), body.get(i + 2).copied().and_then(hex)) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
            // A soft line break (whatever spaces were left before it).
            let mut j = i + 1;
            while j < body.len() && matches!(body[j], b' ' | b'\t') {
                j += 1;
            }
            if body.get(j) == Some(&b'\r') && body.get(j + 1) == Some(&b'\n') {
                i = j + 2;
                continue;
            }
            if body.get(j) == Some(&b'\n') {
                i = j + 1;
                continue;
            }
        }
        out.push(b);
        i += 1;
    }
    out
}

/// Bytes in `charset` as text (unknown ones as UTF-8).
fn decode(bytes: &[u8], charset: &str) -> String {
    let label = charset.trim().trim_matches('"');
    // (RFC 2231's language after a `*`: "utf-8*en".)
    let label = label.split('*').next().unwrap_or(label);
    let encoding = encoding_rs::Encoding::for_label(label.as_bytes()).unwrap_or(encoding_rs::UTF_8);
    encoding.decode(bytes).0.into_owned()
}

/// A header's encoded words (`=?utf-8?B?…?=`, `=?iso-8859-1?Q?…?=`)
/// decoded; spaces between two of them dropped.
pub fn decode_words(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    let mut last_was_word = false;
    while let Some(start) = rest.find("=?") {
        let (before, from) = rest.split_at(start);
        let decoded = encoded_word(from);
        match decoded {
            Some((text, used)) => {
                if !(last_was_word && before.trim().is_empty()) {
                    out.push_str(before);
                }
                out.push_str(&text);
                rest = &from[used..];
                last_was_word = true;
            }
            None => {
                out.push_str(before);
                out.push_str("=?");
                rest = &from[2..];
                last_was_word = false;
            }
        }
    }
    out.push_str(rest);
    out
}

/// One encoded word at the start of `s`: its text and how many bytes it
/// took.
fn encoded_word(s: &str) -> Option<(String, usize)> {
    let inner = s.strip_prefix("=?")?;
    let q1 = inner.find('?')?;
    let charset = &inner[..q1];
    let after = &inner[q1 + 1..];
    let q2 = after.find('?')?;
    let enc = &after[..q2];
    let data_from = &after[q2 + 1..];
    let end = data_from.find("?=")?;
    let data = &data_from[..end];
    if data.contains(' ') {
        return None;
    }
    let bytes = match enc {
        "B" | "b" => base64(data.as_bytes()),
        "Q" | "q" => {
            let under: Vec<u8> = data.bytes().map(|b| if b == b'_' { b' ' } else { b }).collect();
            quoted_printable(&under)
        }
        _ => return None,
    };
    let used = 2 + q1 + 1 + q2 + 1 + end + 2;
    Some((decode(&bytes, charset), used))
}

/// A From header's name and address ("Acme <no-reply@acme.example>",
/// "\"Acme, Inc.\" <…>", "no-reply@acme.example (Acme)", a bare address).
fn mailbox(from: &str) -> (String, String) {
    let from = from.trim();
    if let (Some(lt), Some(gt)) = (from.rfind('<'), from.rfind('>'))
        && lt < gt
    {
        let address = from[lt + 1..gt].trim().to_ascii_lowercase();
        let name = squeeze(from[..lt].trim().trim_matches('"').replace("\\\"", "\"").trim());
        return (name, address);
    }
    if let (Some(open), Some(close)) = (from.find('('), from.rfind(')'))
        && open < close
    {
        return (squeeze(from[open + 1..close].trim()), from[..open].trim().to_ascii_lowercase());
    }
    (String::new(), from.to_ascii_lowercase())
}

/// Runs of white space made one space.
pub(crate) fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The tags whose content is never words.
pub(crate) const UNSEEN: &[&str] = &["style", "script", "head", "title", "noscript", "template", "svg"];

/// Tags that begin or end a line of their own.
const BLOCKS: &[&str] = &[
    "br",
    "p",
    "div",
    "tr",
    "li",
    "ul",
    "ol",
    "table",
    "tbody",
    "thead",
    "tfoot",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "hr",
    "blockquote",
    "pre",
    "section",
    "article",
    "header",
    "footer",
    "center",
    "td",
    "th",
    "dt",
    "dd",
    "address",
    "form",
    "fieldset",
    "nav",
    "main",
];

/// An HTML part's words: its tags left out, a block's a line of its own,
/// entities as their characters, no zero-width or soft-hyphen characters
/// (a preheader's padding), spaces squeezed and empty lines too.
pub fn html_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 3);
    let b = html.as_bytes();
    let mut i = 0;
    let mut text_from = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        out.push_str(&entities(&html[text_from..i]));
        // A comment, or a doctype or a CDATA.
        if html[i..].starts_with("<!--") {
            i = html[i + 4..].find("-->").map_or(b.len(), |e| i + 4 + e + 3);
            text_from = i;
            continue;
        }
        let close = tag_end(b, i);
        let tag = tag_inside(html, i, close);
        let closing = tag.starts_with('/');
        let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
        i = close;
        text_from = i;
        if !closing && UNSEEN.contains(&name.as_str()) && !tag.ends_with('/') {
            // Its content, up to its end tag, isn't words.
            let end = format!("</{name}");
            let lower_from = i;
            let found = find_ignoring_case(&html[lower_from..], &end);
            i = match found {
                Some(at) => tag_end(b, lower_from + at),
                None => b.len(),
            };
            text_from = i;
            continue;
        }
        if BLOCKS.contains(&name.as_str()) {
            out.push('\n');
        } else if name == "img" {
            // (An image's words, as a code is sometimes only shown so: its
            // alt text.)
            if let Some(alt) = attribute(tag, "alt") {
                out.push_str(&entities(&alt));
            }
        }
    }
    if text_from < b.len() {
        out.push_str(&entities(&html[text_from..]));
    }
    tidy(&out)
}

/// Where the tag that opens at `at` ends (just past its `>`), quotes in
/// it passed over.
pub(crate) fn tag_end(b: &[u8], at: usize) -> usize {
    let mut quote: Option<u8> = None;
    let mut i = at + 1;
    while i < b.len() {
        match (quote, b[i]) {
            (Some(q), c) if c == q => quote = None,
            (None, b'"' | b'\'') => quote = Some(b[i]),
            (None, b'>') => return i + 1,
            _ => {}
        }
        i += 1;
    }
    b.len()
}

/// A tag's words, between its `<` at `at` and its end (`tag_end`'s
/// `close`): up to its `>`, or to the end of what there is where it has
/// none (a message cut short inside a tag). Taken as one byte before
/// `close` always, a tag cut after a letter of two bytes or more ("é")
/// was cut inside it, and the worker reading the mail panicked.
pub(crate) fn tag_inside(html: &str, at: usize, close: usize) -> &str {
    let end = if close > at + 1 && html.as_bytes()[close - 1] == b'>' { close - 1 } else { close };
    html.get(at + 1..end.max(at + 1)).unwrap_or("")
}

pub(crate) fn find_ignoring_case(hay: &str, needle: &str) -> Option<usize> {
    let n = needle.len();
    hay.as_bytes().windows(n).position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// An attribute's value in a tag's text.
pub(crate) fn attribute(tag: &str, name: &str) -> Option<String> {
    let at = find_ignoring_case(tag, &format!("{name}="))?;
    let rest = &tag[at + name.len() + 1..];
    let value = match rest.chars().next()? {
        q @ ('"' | '\'') => rest[1..].split(q).next()?,
        _ => rest.split(|c: char| c.is_whitespace() || c == '>' || c == '/').next()?,
    };
    Some(value.to_owned())
}

/// Text with its entities as their characters.
pub(crate) fn entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let semi = after.find(';').filter(|&p| p <= 10);
        let decoded = semi.and_then(|p| entity(&after[..p]).map(|c| (c, p)));
        match decoded {
            Some((c, p)) => {
                out.push_str(c.as_str());
                rest = &after[p + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<String> {
    if let Some(num) = name.strip_prefix('#') {
        let n = match num.strip_prefix(['x', 'X']) {
            Some(h) => u32::from_str_radix(h, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(n).map(String::from);
    }
    let c = match name {
        "nbsp" | "ensp" | "emsp" | "thinsp" => ' ',
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "rsquo" | "lsquo" => '’',
        "rdquo" | "ldquo" => '”',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "middot" | "bull" => '·',
        "zwnj" | "zwj" | "shy" => '\u{200b}',
        _ => return None,
    };
    Some(c.to_string())
}

/// Spaces squeezed in each line, characters that show nothing left out,
/// and no empty lines.
fn tidy(s: &str) -> String {
    let unseen = |c: char| matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}' | '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{180e}');
    s.split('\n').map(|line| line.chars().filter(|c| !unseen(*c)).collect::<String>()).map(|line| squeeze(&line)).filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n")
}

/// Characters that show nothing (a preheader's padding), left out.
pub(crate) fn visible(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}' | '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{180e}')).collect()
}

// Messages read whole, for Mail (`read`): who it's from and to, when,
// what it answers, its text and its HTML, and its attachments, each
// where it is among the parts so it can be had whole later (`part`).

/// Someone a message is from or to: the name the message gives (its
/// encoded words decoded), and the address, lower case.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Person {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub address: String,
}

impl Person {
    pub fn new(name: impl Into<String>, address: impl Into<String>) -> Person {
        Person { name: name.into(), address: address.into().to_ascii_lowercase() }
    }

    /// How they're shown: their name, else their address.
    pub fn shown(&self) -> &str {
        if self.name.is_empty() { &self.address } else { &self.name }
    }

    /// Their first name ("Ada" of "Ada Lovelace"; of "Lovelace, Ada",
    /// "Ada"), else what's before the @ of their address.
    pub fn first(&self) -> &str {
        let name = self.name.trim();
        if name.is_empty() {
            return self.address.split('@').next().unwrap_or(&self.address);
        }
        match name.split_once(", ") {
            Some((_, given)) if !given.contains(' ') => given,
            _ => name.split_whitespace().next().unwrap_or(name),
        }
    }
}

/// A message read whole.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mail {
    /// Its Message-ID, without its brackets ("" if it has none).
    pub id: String,
    /// The Message-ID it answers, and those of the conversation before
    /// it (References), oldest first.
    pub in_reply_to: String,
    pub references: Vec<String>,
    pub from: Person,
    pub reply_to: Vec<Person>,
    pub to: Vec<Person>,
    pub cc: Vec<Person>,
    pub bcc: Vec<Person>,
    pub subject: String,
    /// When it was written (its Date, in Unix seconds), if it says.
    pub date: Option<i64>,
    /// Its plain text part's words (`format=flowed` lines joined), else
    /// its HTML part's.
    pub text: String,
    /// Its HTML part, as it came: what `rich::from_html` makes blocks of.
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
}

/// One of a message's attachments.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Attachment {
    pub name: String,
    /// Its type, lower case ("image/png").
    pub kind: String,
    /// How big it is undone (base64's three bytes in four).
    pub size: usize,
    /// Where it is: its place among each multipart's parts, from the top.
    pub part: Vec<u16>,
    /// Meant to be shown in the message (an image its HTML names).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub inline: bool,
}

/// The message in `raw`, read whole (as much as there is).
pub fn read(raw: &[u8]) -> Mail {
    let (head, body) = split(raw);
    read_parts(head, body)
}

/// A message read from separate header and body slices (for split IMAP
/// `HEADER.FIELDS` and `TEXT` fetches).
pub fn read_parts(head: &[u8], body: &[u8]) -> Mail {
    let headers = Headers::parse(head);
    let get = |name: Header| headers.get(name).unwrap_or_default();
    let ids = |v: &str| -> Vec<String> { v.split(['<', '>', ' ', '\t', ',']).map(str::trim).filter(|s| s.contains('@') || s.len() > 6).map(str::to_owned).collect() };
    let mut found = Found::default();
    let mut path = Vec::new();
    walk_whole(&headers, body, &mut found, &mut path, 0);
    let (plain, html) = (found.plain.take(), found.html.take());
    let text = match (&plain, &html) {
        (Some(p), _) if !p.trim().is_empty() => p.clone(),
        (_, Some(h)) => html_text(h),
        (Some(p), None) => p.clone(),
        (None, None) => String::new(),
    };
    let from = addresses(get(Header::From)).into_iter().next().unwrap_or_default();
    Mail {
        id: message_id(get(Header::MessageId)),
        in_reply_to: ids(get(Header::InReplyTo)).into_iter().next().unwrap_or_default(),
        references: ids(get(Header::References)),
        from,
        reply_to: addresses(get(Header::ReplyTo)),
        to: addresses(get(Header::To)),
        cc: addresses(get(Header::Cc)),
        bcc: addresses(get(Header::Bcc)),
        subject: squeeze(&decode_words(get(Header::Subject))),
        date: date(get(Header::Date)),
        text: text.trim_end().to_owned(),
        html,
        attachments: found.attachments,
    }
}

/// A message's own type, lower case ("multipart/mixed"), from its head.
pub fn kind(raw: &[u8]) -> String {
    let (head, _) = split(raw);
    kind_of_headers(head)
}

/// A message's own type, lower case ("multipart/mixed"), from its header
/// bytes alone.
pub fn kind_of_headers(head: &[u8]) -> String {
    value_and_params(Headers::parse(head).get(Header::ContentType).unwrap_or("text/plain")).0
}

/// A Message-ID header's id, without its brackets.
pub fn message_id(value: &str) -> String {
    value.trim().trim_start_matches('<').split('>').next().unwrap_or_default().trim().to_owned()
}

/// What the walk finds.
#[derive(Default)]
struct Found {
    plain: Option<String>,
    html: Option<String>,
    attachments: Vec<Attachment>,
}

/// An attachment's name: RFC 2231's (`filename*=utf-8''%E2%82%AC.pdf`,
/// in pieces `filename*0*=`…), else the plain parameter (encoded words
/// decoded: what many programs send).
fn file_name(params: &[(String, String)], name: &str) -> Option<String> {
    let mut pieces: Vec<(usize, bool, &str)> = Vec::new();
    for (n, v) in params {
        let Some(rest) = n.strip_prefix(name) else { continue };
        let (number, encoded) = match rest {
            "" => (usize::MAX, false),
            "*" => (0, true),
            r => {
                let r = r.trim_start_matches('*');
                let encoded = n.ends_with('*');
                let digits = r.trim_end_matches('*');
                match digits.parse::<usize>() {
                    Ok(i) => (i, encoded),
                    Err(_) => continue,
                }
            }
        };
        pieces.push((number, encoded, v.as_str()));
    }
    if pieces.iter().any(|(n, ..)| *n != usize::MAX) {
        pieces.retain(|(n, ..)| *n != usize::MAX);
        pieces.sort_by_key(|(n, ..)| *n);
        let mut charset = "utf-8".to_owned();
        let mut bytes = Vec::new();
        for (i, (_, encoded, v)) in pieces.iter().enumerate() {
            let mut v = *v;
            if *encoded
                && i == 0
                && let Some((cs, rest)) = v.split_once('\'')
            {
                charset = cs.to_owned();
                v = rest.split_once('\'').map_or(rest, |(_, r)| r);
            }
            if *encoded {
                let b = v.as_bytes();
                let mut j = 0;
                while j < b.len() {
                    if b[j] == b'%'
                        && let (Some(h), Some(l)) = (b.get(j + 1).copied().and_then(hex), b.get(j + 2).copied().and_then(hex))
                    {
                        bytes.push(h << 4 | l);
                        j += 3;
                        continue;
                    }
                    bytes.push(b[j]);
                    j += 1;
                }
            } else {
                bytes.extend_from_slice(v.as_bytes());
            }
        }
        let name = decode(&bytes, &charset);
        return (!name.trim().is_empty()).then(|| name.trim().to_owned());
    }
    pieces.first().map(|(_, _, v)| decode_words(v).trim().to_owned()).filter(|n| !n.is_empty())
}

/// A part's bytes, its transfer encoding undone.
fn undone(headers: &Headers, body: &[u8]) -> Vec<u8> {
    let (encoding, _) = value_and_params(headers.get(Header::ContentTransferEncoding).unwrap_or("7bit"));
    match encoding.as_str() {
        "base64" => base64(body),
        "quoted-printable" => quoted_printable(body),
        _ => body.to_vec(),
    }
}

/// A plain text part whose lines are `format=flowed` (RFC 3676): a line
/// ending in a space goes on in the next (its space dropped too where
/// `delsp=yes`); quoted lines join only lines of the same depth.
fn unflowed(text: &str, delsp: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut joining: Option<usize> = None;
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let depth = line.chars().take_while(|c| *c == '>').count();
        let mut content = &line[depth..];
        // (Space-stuffed: a leading space is the sender's, to protect it.)
        if content.starts_with(' ') {
            content = &content[1..];
        }
        match joining {
            Some(d) if d == depth => {}
            Some(_) => {
                out.push('\n');
                out.push_str(&">".repeat(depth));
                if depth > 0 {
                    out.push(' ');
                }
            }
            None => {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&">".repeat(depth));
                if depth > 0 {
                    out.push(' ');
                }
            }
        }
        // (The signature's separator is never flowed.)
        let soft = content.ends_with(' ') && content != "-- ";
        if soft {
            out.push_str(if delsp { &content[..content.len() - 1] } else { content });
            joining = Some(depth);
        } else {
            out.push_str(content);
            joining = None;
        }
    }
    out
}

fn walk_whole(headers: &Headers, body: &[u8], found: &mut Found, path: &mut Vec<u16>, depth: usize) {
    let (kind, params) = value_and_params(headers.get(Header::ContentType).unwrap_or("text/plain"));
    let (disposition, dparams) = value_and_params(headers.get(Header::ContentDisposition).unwrap_or_default());
    if kind.starts_with("multipart/") {
        let Some(boundary) = param(&params, "boundary") else { return };
        if depth >= DEEPEST {
            return;
        }
        for (i, part) in multipart(body, boundary).into_iter().enumerate() {
            let (head, body) = split(part);
            path.push(i as u16);
            walk_whole(&Headers::parse(head), body, found, path, depth + 1);
            path.pop();
        }
        return;
    }
    let name = file_name(&dparams, "filename").or_else(|| file_name(&params, "name"));
    let text = kind == "text/plain" || kind.is_empty() || kind == "text/html";
    if text && disposition != "attachment" && name.is_none() {
        let bytes = undone(headers, body);
        let words = decode(&bytes, param(&params, "charset").unwrap_or("utf-8"));
        if kind == "text/html" {
            if found.html.is_none() {
                found.html = Some(words);
                return;
            }
        } else if found.plain.is_none() {
            let flowed = param(&params, "format").is_some_and(|f| f.eq_ignore_ascii_case("flowed"));
            let delsp = param(&params, "delsp").is_some_and(|d| d.eq_ignore_ascii_case("yes"));
            found.plain = Some(if flowed { unflowed(&words, delsp) } else { words.replace("\r\n", "\n") });
            return;
        }
    }
    // An attachment: anything else (a forwarded message among them).
    let encoded_len = |b: &[u8]| b.iter().filter(|c| !c.is_ascii_whitespace() && **c != b'=').count();
    let (encoding, _) = value_and_params(headers.get(Header::ContentTransferEncoding).unwrap_or("7bit"));
    let size = if encoding == "base64" { encoded_len(body) * 3 / 4 } else { body.len() };
    let name = name.unwrap_or_else(|| match kind.as_str() {
        "message/rfc822" => {
            let (h, _) = split(body);
            let subject = squeeze(&decode_words(Headers::parse(h).get(Header::Subject).unwrap_or_default()));
            if subject.is_empty() { "Forwarded Message.eml".to_owned() } else { format!("{subject}.eml") }
        }
        "text/calendar" => "Invitation.ics".to_owned(),
        k if k.starts_with("image/") => format!("Picture.{}", k.trim_start_matches("image/").replace("jpeg", "jpg")),
        _ => "Attachment".to_owned(),
    });
    let inline = disposition == "inline" || (disposition.is_empty() && headers.get(Header::ContentId).is_some() && kind.starts_with("image/"));
    found.attachments.push(Attachment { name: visible(&name), kind: if kind.is_empty() { "application/octet-stream".into() } else { kind }, size, part: path.clone(), inline });
}

/// Part `path` of the message in `raw` (as `Attachment::part` says it):
/// its type and its bytes, undone. None: no such part.
pub fn part(raw: &[u8], path: &[u16]) -> Option<(String, Vec<u8>)> {
    let (mut head, mut body) = split(raw);
    for &i in path {
        let headers = Headers::parse(head);
        let (kind, params) = value_and_params(headers.get(Header::ContentType).unwrap_or("text/plain"));
        if !kind.starts_with("multipart/") {
            return None;
        }
        let boundary = param(&params, "boundary")?;
        let parts = multipart(body, boundary);
        (head, body) = split(parts.get(usize::from(i))?);
    }
    let headers = Headers::parse(head);
    let (kind, _) = value_and_params(headers.get(Header::ContentType).unwrap_or("text/plain"));
    Some((kind, undone(&headers, body)))
}

/// An address list's people (To, Cc: names quoted or not, comments,
/// encoded words, groups), each with an address.
/// The pieces of an address list, as its commas part them (not those
/// in quotes or brackets), a group's name left out.
fn pieces(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut piece = String::new();
    let (mut quoted, mut escaped, mut angle, mut paren) = (false, false, 0usize, 0usize);
    let flush = |piece: &mut String, out: &mut Vec<String>| {
        if !piece.trim().is_empty() {
            out.push(piece.trim().to_owned());
        }
        piece.clear();
    };
    for c in value.chars() {
        if escaped {
            piece.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if quoted => {
                escaped = true;
                piece.push(c);
            }
            '"' if paren == 0 => {
                quoted = !quoted;
                piece.push(c);
            }
            '<' if !quoted => {
                angle += 1;
                piece.push(c);
            }
            '>' if !quoted => {
                angle = angle.saturating_sub(1);
                piece.push(c);
            }
            '(' if !quoted => {
                paren += 1;
                piece.push(c);
            }
            ')' if !quoted => {
                paren = paren.saturating_sub(1);
                piece.push(c);
            }
            // (A group's name, "Team: a@x, b@y;", isn't anyone.)
            ':' if !quoted && angle == 0 && paren == 0 && !piece.contains('@') => piece.clear(),
            ',' | ';' if !quoted && angle == 0 && paren == 0 => flush(&mut piece, &mut out),
            _ => piece.push(c),
        }
    }
    flush(&mut piece, &mut out);
    out
}

pub fn addresses(value: &str) -> Vec<Person> {
    pieces(value)
        .iter()
        .filter_map(|piece| {
            let (name, address) = mailbox(piece);
            address.contains('@').then(|| Person { name: squeeze(&decode_words(&name)), address })
        })
        .collect()
}

/// The addresses typed in a field (To, Cc, Bcc), each one: Err names one
/// that isn't an address ("bob@example.org, carol" sent to Bob alone,
/// as if carol weren't there: Astra's review).
pub fn typed_addresses(value: &str) -> Result<Vec<Person>, String> {
    let mut out = Vec::new();
    for piece in pieces(value) {
        let (name, address) = mailbox(&piece);
        let (local, domain) = address.rsplit_once('@').unwrap_or_default();
        if local.is_empty() || domain.is_empty() || address.contains(char::is_whitespace) {
            return Err(format!("“{piece}” isn’t an address"));
        }
        out.push(Person { name: squeeze(&decode_words(&name)), address });
    }
    Ok(out)
}

/// Unix seconds of a date as its parts say it, at `offset` seconds east
/// of UTC.
pub(crate) fn unix(year: i64, month: i64, day: i64, h: i64, m: i64, s: i64, offset: i64) -> i64 {
    // (Howard Hinnant's days_from_civil.)
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + h * 3600 + m * 60 + s - offset
}

/// A month's number from its name's first three letters.
pub(crate) fn month_number(name: &str) -> Option<i64> {
    let n = name.get(..3)?;
    ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"].iter().position(|m| n.eq_ignore_ascii_case(m)).map(|i| i as i64 + 1)
}

/// A Date header in Unix seconds ("Tue, 17 Nov 2026 13:45:02 +0000", the
/// weekday and seconds left out, an old zone's name, a comment after).
pub fn date(value: &str) -> Option<i64> {
    let mut clean = String::with_capacity(value.len());
    let mut depth = 0usize;
    for c in value.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => clean.push(c),
            _ => {}
        }
    }
    let mut words: Vec<&str> = clean.split(|c: char| c.is_whitespace() || c == ',').filter(|w| !w.is_empty()).collect();
    if words.len() > 1 && words[0].chars().all(|c| c.is_ascii_alphabetic()) {
        // A weekday before the day ("Tue, 17 Nov…"), not a month before
        // it ("Nov 17 2026").
        let month_first = month_number(words[0]).is_some() && words[1].parse::<i64>().is_ok() && words.get(2).is_some_and(|w| w.parse::<i64>().is_ok());
        if !month_first {
            words.remove(0);
        }
    }
    // (Some write the month first: "Nov 17 2026".)
    let (day, month) = match (words.first()?.parse::<i64>(), month_number(words.get(1)?)) {
        (Ok(d), Some(m)) => (d, m),
        _ => (words.get(1)?.parse::<i64>().ok()?, month_number(words.first()?)?),
    };
    let mut year: i64 = words.get(2)?.parse().ok()?;
    if year < 50 {
        year += 2000;
    } else if year < 1000 {
        year += 1900;
    }
    // (A year a message can have: one past i64's seconds, made into
    // them, wrapped or panicked: Astra's review.)
    if !(1900..=9999).contains(&year) {
        return None;
    }
    let mut t = words.get(3).copied().unwrap_or("00:00").split(':').map(|p| p.parse::<i64>().ok());
    let (h, m, s) = (t.next().flatten()?, t.next().flatten().unwrap_or(0), t.next().flatten().unwrap_or(0));
    let offset = match words.get(4).copied().unwrap_or("+0000") {
        // (Four digits, checked as digits: a zone of letters of two
        // bytes, "+aéé", was sliced inside one, and panicked.)
        z if z.starts_with(['+', '-']) && z.get(1..5).is_some_and(|d| d.bytes().all(|b| b.is_ascii_digit())) => {
            let sign = if z.starts_with('-') { -1 } else { 1 };
            let n: i64 = z.get(1..5)?.parse().ok()?;
            sign * ((n / 100) * 3600 + (n % 100) * 60)
        }
        z => {
            let hours = match z.to_ascii_uppercase().as_str() {
                "EST" => -5,
                "EDT" => -4,
                "CST" => -6,
                "CDT" => -5,
                "MST" => -7,
                "MDT" => -6,
                "PST" => -8,
                "PDT" => -7,
                // (UT, UTC, GMT, Z, and what isn't known.)
                _ => 0,
            };
            hours * 3600
        }
    };
    ((1..=12).contains(&month) && (1..=31).contains(&day) && (0..24).contains(&h) && (0..60).contains(&m) && (0..61).contains(&s)).then(|| unix(year, month, day, h, m, s, offset))
}

/// The start of what a message says, for a list's second line: its own
/// words (what it quotes, and the line that says who wrote that, left
/// out), on one line, at most `most` characters, ending at a word.
pub fn snippet(text: &str, most: usize) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let l = line.trim();
        if l.starts_with('>') {
            continue;
        }
        // ("On Tue, Nov 17, 2026 at 9:00 AM Ada <ada@x> wrote:")
        if l.ends_with("wrote:") && (l.starts_with("On ") || l.contains('@')) {
            break;
        }
        if l == "--" || l == "-- " {
            break;
        }
        if l.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&squeeze(&visible(l)));
        if out.chars().count() > most {
            break;
        }
    }
    if out.chars().count() <= most {
        return out;
    }
    let cut: String = out.chars().take(most).collect();
    let at = cut.rfind(' ').filter(|&i| i > most / 2).unwrap_or(cut.len());
    format!("{}…", cut[..at].trim_end_matches([',', '.', ';', ':', ' ']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headers_and_encoded_words() {
        assert_eq!(decode_words("=?UTF-8?B?WW91ciBjb2RlOiA0ODI5MTM=?="), "Your code: 482913");
        assert_eq!(decode_words("=?iso-8859-1?Q?Best=E4tigungscode_ist?= 482913"), "Bestätigungscode ist 482913");
        // (Spaces between two encoded words are dropped; others kept.)
        assert_eq!(decode_words("=?utf-8?q?Your_?= =?utf-8?q?code?= is here"), "Your code is here");
        assert_eq!(decode_words("Plain =? not one"), "Plain =? not one");
        assert_eq!(mailbox("\"Acme, Inc.\" <No-Reply@Acme.example>"), ("Acme, Inc.".into(), "no-reply@acme.example".into()));
        assert_eq!(mailbox("no-reply@acme.example (Acme)"), ("Acme".into(), "no-reply@acme.example".into()));
        assert_eq!(mailbox("no-reply@acme.example"), ("".into(), "no-reply@acme.example".into()));
        let (v, p) = value_and_params("multipart/alternative;\r\n\tboundary=\"b1;x\"; charset=UTF-8");
        assert_eq!(v, "multipart/alternative");
        assert_eq!(param(&p, "boundary"), Some("b1;x"));
        assert_eq!(param(&p, "charset"), Some("UTF-8"));
    }

    #[test]
    fn transfer_encodings() {
        assert_eq!(quoted_printable(b"Your code =\r\nis 48=3D2913 caf=C3=A9"), "Your code is 48=2913 café".as_bytes());
        assert_eq!(base64(b"WW91ciBj\r\nb2RlIGlz\r\nIDQ4MjkxMw"), b"Your code is 482913");
        assert_eq!(decode(b"Best\xe4tigung", "ISO-8859-1"), "Bestätigung");
        assert_eq!(decode(b"Best\xc3\xa4tigung", "utf8"), "Bestätigung");
    }

    /// A message as a service sends one: a plain part that only says to
    /// look at the HTML one, and the HTML one (quoted-printable, a style
    /// sheet, a hidden preheader, the code in a cell of its own).
    #[test]
    fn multipart_alternative_with_html() {
        let raw = concat!(
            "From: =?utf-8?q?Acme?= <no-reply@acme.example>\r\n",
            "Subject: Your sign-in\r\n code\r\n",
            "MIME-Version: 1.0\r\n",
            "Content-Type: multipart/alternative; boundary=\"XX\"\r\n",
            "\r\n",
            "This is a multi-part message.\r\n",
            "--XX\r\n",
            "Content-Type: text/plain; charset=utf-8\r\n",
            "\r\n",
            "Open this message in a browser that shows HTML.\r\n",
            "--XX\r\n",
            "Content-Type: text/html; charset=utf-8\r\n",
            "Content-Transfer-Encoding: quoted-printable\r\n",
            "\r\n",
            "<html><head><style>td { color: #333; } .x{width:600px}</style><title>Ac=\r\n",
            "me</title></head><body><div style=3D\"display:none\">Sign in&nbsp;&zwnj;&nbsp;&zwnj;</div>",
            "<table><tr><td>Your verification code is:</td></tr><tr><td><b>482913</b></td></tr>",
            "<tr><td>It expires in 10&nbsp;minutes.</td></tr></table>",
            "<!-- 999999 --><script>var x = 123456;</script></body></html>\r\n",
            "--XX--\r\n",
        );
        let m = parse(raw.as_bytes());
        assert_eq!(m.from, "Acme");
        assert_eq!(m.address, "no-reply@acme.example");
        assert_eq!(m.subject, "Your sign-in code");
        assert_eq!(m.text, "Sign in\nYour verification code is:\n482913\nIt expires in 10 minutes.");
    }

    /// Nested multiparts (mixed, then related, then alternative), base64
    /// text, an attachment passed over, a part cut short.
    #[test]
    fn nested_parts() {
        let raw = concat!(
            "From: GitHub <noreply@github.com>\n",
            "Subject: [GitHub] Please verify your device\n",
            "Content-Type: multipart/mixed; boundary=outer\n",
            "\n",
            "--outer\n",
            "Content-Type: multipart/alternative; boundary=inner\n",
            "\n",
            "--inner\n",
            "Content-Type: text/plain; charset=\"us-ascii\"\n",
            "Content-Transfer-Encoding: base64\n",
            "\n",
            "VmVyaWZpY2F0aW9uIGNvZGU6IDQ4MjkxMw==\n",
            "--inner--\n",
            "--outer\n",
            "Content-Type: text/plain\n",
            "Content-Disposition: attachment; filename=a.txt\n",
            "\n",
            "123456\n",
            "--outer\n",
            "Content-Type: text/html\n",
            "\n",
            "<p>cut short",
        );
        let m = parse(raw.as_bytes());
        assert_eq!(m.from, "GitHub");
        assert_eq!(m.text, "Verification code: 482913");
    }

    /// A button's address is only in the HTML part: kept, with what the
    /// button says, whichever part gives the words.
    #[test]
    fn a_messages_links() {
        let raw = b"From: Acme <login@mail.acme.example>\r\nSubject: Your secure link to Acme is here\r\nContent-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSign in to Acme\r\nClick the button below to finish signing in. This link expires in 10 minutes.\r\nSign in\r\n--b\r\nContent-Type: text/html\r\n\r\n<html><body><p>Click the button below to finish signing in.</p><A class=\"btn\"\r\n HREF=\"https://acme.example/magic-link?t=abc&amp;u=7#x\"><span>Sign&nbsp;in</span></A> <a href='http://acme.example/plain'>old</a> <a href=\"https://acme.example/help\"><img alt=\"Help\" src=\"x.png\"></a><abbr title=\"x\">not a link</abbr></body></html>\r\n--b--\r\n";
        let m = parse(raw);
        assert!(m.text.starts_with("Sign in to Acme"));
        assert_eq!(m.links, [Link { text: "Sign in".into(), url: "https://acme.example/magic-link?t=abc&u=7#x".into() }, Link { text: "Help".into(), url: "https://acme.example/help".into() }]);
        // Plain text alone: the addresses written out.
        let m = parse(b"From: a@b.example\r\nSubject: Sign in\r\n\r\nUse this link to sign in: https://acme.example/l/abc123def.\r\nNothing else.\r\n");
        assert_eq!(m.links, [Link { text: "Use this link to sign in:".into(), url: "https://acme.example/l/abc123def".into() }]);
        assert!(parse(b"Subject: hi\r\n\r\nno links\r\n").links.is_empty());
    }

    #[test]
    fn html_words() {
        assert_eq!(html_text("<p>Use <span>4829</span>13</p><p>a&amp;b &#x41;&#66;</p>"), "Use 482913\na&b AB");
        assert_eq!(html_text("<img src=\"x.png\" alt='Code 482913'> <a href=\"x>y\">link</a>"), "Code 482913 link");
        assert_eq!(html_text("<STYLE>p{}</STYLE>Hi<SCRIPT>1</SCRIPT>"), "Hi");
    }

    /// Mail cut short inside a tag (a summary's first 12 KB) whose last
    /// letter takes two bytes or more, and a Date with a zone of such
    /// letters or a time before zero: read, none of it a panic (each of
    /// these panicked a mail worker, Astra's and Neon's reviews).
    #[test]
    fn typed_addresses_and_far_years() {
        // Each piece typed an address, or Err naming the one that isn't
        // (a quoted name's comma isn't a piece's end).
        assert_eq!(typed_addresses("\"Doe, John\" <j@x.example>, bob@y.example").unwrap().len(), 2);
        assert_eq!(typed_addresses("bob@y.example, carol").unwrap_err(), "“carol” isn’t an address");
        assert!(typed_addresses("").unwrap().is_empty());
        // A year past what a message has: no date, not a wrap or a panic.
        assert_eq!(date("Tue, 17 Nov 99999999999 13:45:02 +0000"), None);
        assert_eq!(date("Tue, 17 Nov 9223372036854775807 13:45:02 +0000"), None);
        assert!(date("Tue, 17 Nov 2026 13:45:02 +0000").is_some());
    }

    #[test]
    fn cut_short_and_odd_dates() {
        for cut in ["<p>Hi</p><a title=\"é", "<p>Hi</p><a href=\"https://x.example\">x</a><img alt=日本", "<b>Ada</b><span \u{FFFD}"] {
            let _ = html_text(cut);
            let _ = html_links(cut);
            let _ = crate::rich::from_html(cut);
            let raw = format!("Subject: Cut\r\nContent-Type: text/html; charset=utf-8\r\n\r\n{cut}");
            let _ = read(raw.as_bytes());
        }
        assert_eq!(html_text("<p>Hi</p><a title=\"é"), "Hi");
        assert_eq!(date("Tue, 17 Nov 2026 12:00:00 +aéé"), date("Tue, 17 Nov 2026 12:00:00 +0000"));
        assert_eq!(date("Tue, 17 Nov 2026 -1:00:00 +0000"), None);
        assert_eq!(date("Tue, 17 Nov 2026 12:-5:00 +0000"), None);
        assert_eq!(date("Tue, 17 Nov 2026 12:00:00 -0500"), date("Tue, 17 Nov 2026 17:00:00 +0000"));
    }

    #[test]
    fn header_all_is_complete_and_read_parts_matches_read() {
        const fn ordinal(h: Header) -> usize {
            match h {
                Header::From => 0,
                Header::To => 1,
                Header::Cc => 2,
                Header::Bcc => 3,
                Header::ReplyTo => 4,
                Header::Subject => 5,
                Header::Date => 6,
                Header::MessageId => 7,
                Header::InReplyTo => 8,
                Header::References => 9,
                Header::ContentType => 10,
                Header::ContentTransferEncoding => 11,
                Header::ContentDisposition => 12,
                Header::ContentId => 13,
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut seen_lower = std::collections::HashSet::new();
        let mut mask = 0u32;
        for &h in Header::ALL {
            assert!(seen.insert(h), "duplicate Header variant: {h:?}");
            assert!(seen_lower.insert(h.lower_name()), "duplicate lower_name: {}", h.lower_name());
            assert_eq!(h.wire_name().to_ascii_lowercase(), h.lower_name());
            mask |= 1 << ordinal(h);
        }
        assert_eq!(Header::ALL.len(), 14);
        assert_eq!(mask, (1u32 << 14) - 1);
        let fields = summary_header_fields();
        let split_fields: Vec<&str> = fields.split_whitespace().collect();
        let expected_fields: Vec<&str> = Header::ALL.iter().map(|h| h.wire_name()).collect();
        assert_eq!(split_fields, expected_fields);

        let mut raw = String::new();
        for i in 0..30 {
            raw.push_str(&format!("Received: from relay-{i:02}.example (relay-{i:02}.example [192.0.2.{}])\r\n\tby mx.example with ESMTPS id id-{i:02}-{}\r\n", (i % 200) + 1, "a".repeat(200),));
            raw.push_str(&format!("ARC-Seal: i={}; a=rsa-sha256; d=example.com; s=arc1;\r\n\tb={}\r\n", i + 1, "b".repeat(250)));
        }
        assert!(raw.len() > 16 * 1024);
        raw.push_str(concat!(
            "From: \"Northside Books\" <news@books.example.org>\r\n",
            "To: <zoe@example.org>\r\n",
            "Cc: \"Kim\" <kim@example.org>\r\n",
            "Bcc: <archive@example.org>\r\n",
            "Reply-To: =?utf-8?Q?Books?= <books@books.example.org>\r\n",
            "Subject: =?utf-8?Q?December=20Newsletter?=\r\n Update\r\n",
            "Date: Sat, 12 Dec 2026 03:55:43 +0000\r\n",
            "Message-ID: <book-1@example.com>\r\n",
            "In-Reply-To: <book-0@example.com>\r\n",
            "References: <book-a@example.com> <book-0@example.com>\r\n",
            "Content-Type: multipart/mixed;\r\n\tboundary=\"outer\"\r\n",
            "Content-Transfer-Encoding: 7bit\r\n",
            "Content-Disposition: inline\r\n",
            "Content-ID: <root-part@example.com>\r\n",
            "X-Ignored-Header: should not affect parsing\r\n",
            "\r\n",
            "--outer\r\n",
            "Content-Type: multipart/alternative; boundary=\"inner\"\r\n",
            "\r\n",
            "--inner\r\n",
            "Content-Type: text/plain; charset=\"utf-8\"\r\n",
            "\r\n",
            "Hello from the bookstore.\r\n",
            "--inner\r\n",
            "Content-Type: text/html; charset=\"utf-8\"\r\n",
            "\r\n",
            "<p>Hello from the <b>bookstore</b>.</p>\r\n",
            "--inner--\r\n",
            "--outer\r\n",
            "Content-Type: image/png\r\n",
            "Content-ID: <logo@example.com>\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "\r\n",
            "iVBORw0KGgo=\r\n",
            "--outer\r\n",
            "Content-Type: application/pdf; name=\"catalog.pdf\"\r\n",
            "Content-Disposition: attachment; filename=\"catalog.pdf\"\r\n",
            "Content-Transfer-Encoding: base64\r\n",
            "\r\n",
            "JVBERi0xLjQK\r\n",
            "--outer--\r\n",
        ));

        let (head, body) = split(raw.as_bytes());
        let mut filtered = Vec::new();
        let mut keep = false;
        for line in String::from_utf8_lossy(head).split('\n') {
            let clean = line.strip_suffix('\r').unwrap_or(line);
            if clean.starts_with([' ', '\t']) {
                if keep {
                    filtered.extend_from_slice(clean.as_bytes());
                    filtered.extend_from_slice(b"\r\n");
                }
            } else if let Some((name, _)) = clean.split_once(':') {
                keep = Header::ALL.iter().any(|h| h.wire_name().eq_ignore_ascii_case(name.trim()));
                if keep {
                    filtered.extend_from_slice(clean.as_bytes());
                    filtered.extend_from_slice(b"\r\n");
                }
            } else {
                keep = false;
            }
        }
        filtered.extend_from_slice(b"\r\n");

        assert_eq!(read_parts(&filtered, body), read(raw.as_bytes()));
        assert_eq!(kind_of_headers(&filtered), kind(raw.as_bytes()));
    }
}
