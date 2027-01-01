//! Removes private details from text that goes into a problem report.
//!
//! A report is shown to the user and saved only where they choose, but it can still be shared.
//! Status text and logs can contain file and folder names, paths, email addresses, server
//! addresses, ids and tokens, so every string passes through here before it reaches the zip.

use std::cmp::Reverse;

const EMAIL: &str = "[email]";
const SERVER: &str = "[server address]";
const PATH: &str = "[path]";
const NAME: &str = "[name]";
const ID: &str = "[id]";
const TOKEN: &str = "[token]";
const REMOVED: &str = "[removed]";
const PLACEHOLDERS: [&str; 7] = [EMAIL, SERVER, PATH, NAME, ID, TOKEN, REMOVED];

const ACTIVITY_VERBS: [&str; 7] = ["Hidden ", "Kept ", "Updated ", "Moved ", "Added ", "Deleted ", "Removed "];
const PROBLEM_STEPS: [&str; 12] = [
    "keep both versions of",
    "copy a share link",
    "check",
    "restore",
    "link",
    "upload",
    "move",
    "add",
    "update",
    "remove",
    "delete",
    "open",
];

/// Fields whose values are private even when they are short or have no predictable pattern.
const FIELDS: &[(&str, &str)] = &[
    ("encrypted_github_token_base64", TOKEN),
    ("encrypted_session_base64", TOKEN),
    ("authorization", TOKEN),
    ("session_token", TOKEN),
    ("access_token", TOKEN),
    ("server_url", SERVER),
    ("passphrase", TOKEN),
    ("password", TOKEN),
    ("file_name", NAME),
    ("filename", NAME),
    ("device_id", ID),
    ("parent_id", ID),
    ("share_id", ID),
    ("session", TOKEN),
    ("secret", TOKEN),
    ("server", SERVER),
    ("node_id", ID),
    ("user_id", ID),
    ("blob_id", ID),
    ("email", EMAIL),
    ("token", TOKEN),
    ("name", NAME),
    ("path", PATH),
    ("kek", TOKEN),
    ("key", TOKEN),
    ("url", SERVER),
    ("id", ID),
];

/// Cleaner that knows the private values on this device and also removes private-looking text.
#[derive(Debug, Clone, Default)]
pub struct Redactor {
    secrets: Vec<(String, &'static str)>,
}

impl Redactor {
    pub fn new() -> Self {
        Self::default()
    }

    /// A value that must never appear in a report. Empty values are ignored.
    pub fn add_secret(&mut self, secret: &str) {
        self.add_labeled_secret(secret, REMOVED);
    }

    /// A server address and the forms it can take in a log line.
    pub fn add_server(&mut self, server: &str) {
        // Without the certificate that may follow it.
        let server = server.split('#').next().unwrap_or(server);
        let server = server.trim().trim_end_matches('/');
        if server.is_empty() {
            return;
        }
        self.add_labeled_secret(server, SERVER);
        let rest = server.split_once("://").map_or(server, |(_, rest)| rest);
        let host = rest.split('/').next().unwrap_or(rest);
        self.add_labeled_secret(host, SERVER);
        if let Some((without_port, port)) = host.rsplit_once(':')
            && port.chars().all(|c| c.is_ascii_digit())
        {
            self.add_labeled_secret(without_port, SERVER);
        }
    }

    /// Clean everything in `text`, keeping line endings.
    pub fn redact(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for part in text.split_inclusive('\n') {
            let (line, ending) = match part.strip_suffix('\n') {
                Some(line) => match line.strip_suffix('\r') {
                    Some(line) => (line, "\r\n"),
                    None => (line, "\n"),
                },
                None => (part, ""),
            };
            out.push_str(&self.redact_line(line));
            out.push_str(ending);
        }
        out
    }

    fn add_labeled_secret(&mut self, secret: &str, label: &'static str) {
        let secret = secret.trim();
        if secret.len() < 3 {
            return;
        }
        let mut variants = vec![secret.to_string()];
        if secret.contains('\\') {
            variants.push(secret.replace('\\', "\\\\"));
        }
        if secret.contains('/') {
            variants.push(secret.replace('/', "\\"));
        }
        for variant in variants {
            if variant.len() >= 3
                && !self
                    .secrets
                    .iter()
                    .any(|(known, _)| known.eq_ignore_ascii_case(&variant))
            {
                self.secrets.push((variant, label));
                self.secrets.sort_by_key(|(known, _)| Reverse(known.len()));
            }
        }
    }

    fn redact_line(&self, line: &str) -> String {
        let replaced = self.replace_secrets(line);
        let (stamp, rest) = split_timestamp(&replaced);
        let body = match self.redact_known_line(rest) {
            Some(redacted) => redacted,
            None => self.scrub_detail(rest),
        };
        let body = self.restore_secret_markers(&body);
        format!("{stamp}{body}")
    }

    fn replace_secrets(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (index, (secret, _)) in self.secrets.iter().enumerate() {
            let marker = format!("\u{e000}{index}\u{e000}");
            out = replace_ignoring_ascii_case(&out, secret, &marker);
        }
        out
    }

    fn restore_secret_markers(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (index, (_, label)) in self.secrets.iter().enumerate() {
            let marker = format!("\u{e000}{index}\u{e000}");
            if out.contains(&marker) {
                out = out.replace(&marker, label);
            }
        }
        out
    }

    fn redact_known_line(&self, line: &str) -> Option<String> {
        for verb in ACTIVITY_VERBS {
            if line.starts_with(verb) {
                return Some(format!("{verb}{NAME}"));
            }
        }

        const CONFLICT: &str = " was changed in two places; the older one is in its version history";
        if line.contains(CONFLICT) {
            return Some(format!("{NAME}{CONFLICT}"));
        }

        if line.starts_with("cannot hide ") {
            return Some(format!("cannot hide {PATH}: it has changes that are not uploaded yet"));
        }

        if line.starts_with("connected ") {
            return Some(format!("connected {PATH}"));
        }

        if let Some(rest) = line.strip_prefix("could not keep ")
            && let Some((_, detail)) = rest.split_once(" on this device: ")
        {
            return Some(format!(
                "could not keep {PATH} on this device: {}",
                self.scrub_detail(detail)
            ));
        }

        if let Some(rest) = line.strip_prefix("could not copy a share link: ") {
            return Some(format!(
                "could not copy a share link: {}",
                self.scrub_detail(rest)
            ));
        }

        if let Some(rest) = line.strip_prefix("could not ") {
            for step in PROBLEM_STEPS {
                if let Some(after) = rest
                    .strip_prefix(step)
                    .and_then(|after| after.strip_prefix(' '))
                {
                    if let Some((_, detail)) = after.split_once(": ") {
                        return Some(format!(
                            "could not {step} {PATH}: {}",
                            self.scrub_detail(detail)
                        ));
                    }
                    return Some(format!("could not {step} {NAME}"));
                }
            }
            if let Some((step, after)) = rest.split_once(' ') {
                if let Some((_, detail)) = after.split_once(": ") {
                    return Some(format!(
                        "could not {step} {PATH}: {}",
                        self.scrub_detail(detail)
                    ));
                }
                return Some(format!("could not {step} {NAME}"));
            }
        }

        if let Some(rest) = line.strip_prefix("Could not ") {
            for step in PROBLEM_STEPS {
                if let Some(after) = rest
                    .strip_prefix(step)
                    .and_then(|after| after.strip_prefix(' '))
                {
                    if after.ends_with(". It will be tried again.") {
                        return Some(format!("Could not {step} {NAME}. It will be tried again."));
                    }
                    return Some(format!("Could not {step} {NAME}"));
                }
            }
            if let Some((step, after)) = rest.split_once(' ') {
                if after.ends_with(". It will be tried again.") {
                    return Some(format!("Could not {step} {NAME}. It will be tried again."));
                }
                return Some(format!("Could not {step} {NAME}"));
            }
        }

        for suffix in [
            " belongs to a different account and was left alone.",
            " belongs to a different vault and was left alone",
            " has changes that are not uploaded yet and cannot be hidden.",
        ] {
            if line.ends_with(suffix) {
                return Some(format!("{NAME}{suffix}"));
            }
        }

        for marker in ["could not ", "Could not "] {
            if let Some(index) = line.find(marker)
                && index > 0
            {
                let (prefix, rest) = line.split_at(index);
                if let Some(cleaned) = self.redact_known_line(rest) {
                    return Some(format!("{}{cleaned}", self.scrub_detail(prefix)));
                }
            }
        }

        None
    }

    fn scrub_detail(&self, text: &str) -> String {
        let text = scrub_fields(text);
        let text = scrub_urls(&text);
        let text = scrub_emails(&text);
        let text = scrub_paths(&text);
        scrub_tokens(&text)
    }
}

/// Clean text without knowing any device-specific values.
pub fn redact(text: &str) -> String {
    Redactor::new().redact(text)
}

/// Alias with an explicit name for callers that prefer it.
pub fn redact_text(text: &str) -> String {
    redact(text)
}

fn split_timestamp(line: &str) -> (&str, &str) {
    let digits = line
        .bytes()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    if digits >= 9 && line.as_bytes().get(digits) == Some(&b' ') {
        line.split_at(digits + 1)
    } else {
        ("", line)
    }
}

fn replace_ignoring_ascii_case(text: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return text.to_string();
    }
    let haystack = text.to_ascii_lowercase();
    let needle = needle.to_ascii_lowercase();
    if !haystack.contains(needle.as_str()) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut from = 0;
    while let Some(offset) = haystack[from..].find(needle.as_str()) {
        let start = from + offset;
        let end = start + needle.len();
        out.push_str(&text[from..start]);
        out.push_str(replacement);
        from = end;
    }
    out.push_str(&text[from..]);
    out
}

fn is_key_boundary(bytes: &[u8], i: usize) -> bool {
    i == 0
        || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_')
}

fn is_value_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b',' | b'}' | b']' | b';' | b'&' | b')')
}

fn scrub_fields(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if is_key_boundary(bytes, i) {
            let mut matched = false;
            for &(field, placeholder) in FIELDS {
                let field_bytes = field.as_bytes();
                let end = i + field_bytes.len();
                if end > bytes.len() || !bytes[i..end].eq_ignore_ascii_case(field_bytes) {
                    continue;
                }
                if end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    continue;
                }
                let mut k = end;
                if k < bytes.len() && (bytes[k] == b'"' || bytes[k] == b'\'') {
                    k += 1;
                }
                while k < bytes.len() && bytes[k] == b' ' {
                    k += 1;
                }
                if k >= bytes.len() || (bytes[k] != b':' && bytes[k] != b'=') {
                    continue;
                }
                k += 1;
                while k < bytes.len() && bytes[k] == b' ' {
                    k += 1;
                }
                if k >= bytes.len() {
                    i = end;
                    matched = true;
                    break;
                }
                let (start, value_end, next_i) = if bytes[k] == b'"' || bytes[k] == b'\'' {
                    let quote = bytes[k];
                    let mut m = k + 1;
                    while m < bytes.len() {
                        if bytes[m] == b'\\' {
                            m += 2;
                            continue;
                        }
                        if bytes[m] == quote {
                            break;
                        }
                        m += 1;
                    }
                    if m < bytes.len() {
                        (k + 1, m, m + 1)
                    } else {
                        (k, bytes.len(), bytes.len())
                    }
                } else if field.eq_ignore_ascii_case("authorization") {
                    // An Authorization value is two words: `Bearer <token>`.
                    let mut m = k;
                    while m < bytes.len()
                        && !matches!(bytes[m], b',' | b';' | b'&' | b')' | b']' | b'}')
                    {
                        m += 1;
                    }
                    (k, m, m)
                } else {
                    let mut m = k;
                    while m < bytes.len() && !is_value_delimiter(bytes[m]) {
                        m += 1;
                    }
                    (k, m, m)
                };
                if value_end > start {
                    out.push_str(&text[copied..start]);
                    out.push_str(placeholder);
                    copied = value_end;
                }
                i = next_i.max(i + 1);
                matched = true;
                break;
            }
            if matched {
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[copied..]);
    out
}

fn scrub_urls(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let mut scheme_len = 0usize;
        for scheme in ["https://", "http://"] {
            let end = i + scheme.len();
            if end <= bytes.len() && bytes[i..end].eq_ignore_ascii_case(scheme.as_bytes()) {
                scheme_len = scheme.len();
                break;
            }
        }
        if scheme_len > 0 {
            let mut j = i + scheme_len;
            while j < bytes.len() {
                let ch = text[j..].chars().next().expect("index is in range");
                if ch.is_whitespace()
                    || matches!(
                        ch,
                        '"' | '\'' | '<' | '>' | '`' | ')' | ']' | '}' | ',' | ';'
                    )
                {
                    break;
                }
                j += ch.len_utf8();
            }
            out.push_str(&text[copied..i]);
            out.push_str(SERVER);
            copied = j;
            i = j;
            continue;
        }
        let ch = text[i..].chars().next().expect("index is in range");
        i += ch.len_utf8();
    }
    out.push_str(&text[copied..]);
    out
}

fn is_email_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(byte, b'.' | b'_' | b'%' | b'+' | b'-')
        || byte >= 0x80
}

fn scrub_emails(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let mut start = i;
            while start > copied && is_email_char(bytes[start - 1]) {
                start -= 1;
            }
            let mut end = i + 1;
            while end < bytes.len() && is_email_char(bytes[end]) {
                end += 1;
            }
            while end > i + 1 && bytes[end - 1] == b'.' {
                end -= 1;
            }
            if start < i && end > i + 1 {
                out.push_str(&text[copied..start]);
                out.push_str(EMAIL);
                copied = end;
                i = end;
                continue;
            }
        }
        let ch = text[i..].chars().next().expect("index is in range");
        i += ch.len_utf8();
    }
    out.push_str(&text[copied..]);
    out
}

enum PathKind {
    Windows,
    Unix,
}

fn scrub_paths(text: &str) -> String {
    let absolute = scrub_absolute_paths(text);
    scrub_relative_paths(&absolute)
}

fn scrub_absolute_paths(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if let Some(kind) = path_start(bytes, i) {
            let end = match kind {
                PathKind::Windows => consume_windows_path(text, i),
                PathKind::Unix => consume_unix_path(text, i),
            };
            if end > i {
                out.push_str(&text[copied..i]);
                out.push_str(PATH);
                copied = end;
                i = end;
                continue;
            }
        }
        let ch = text[i..].chars().next().expect("index is in range");
        i += ch.len_utf8();
    }
    out.push_str(&text[copied..]);
    out
}

fn path_start(bytes: &[u8], i: usize) -> Option<PathKind> {
    if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_') {
        return None;
    }
    if i + 2 < bytes.len()
        && bytes[i].is_ascii_alphabetic()
        && bytes[i + 1] == b':'
        && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
    {
        return Some(PathKind::Windows);
    }
    if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\\' {
        return Some(PathKind::Windows);
    }
    if bytes[i] == b'/'
        && i + 1 < bytes.len()
        && {
            let next = bytes[i + 1];
            next.is_ascii_alphanumeric()
                || matches!(next, b'.' | b'~' | b'-' | b'_')
                || next >= 0x80
        }
    {
        return Some(PathKind::Unix);
    }
    None
}

fn consume_windows_path(text: &str, start: usize) -> usize {
    let mut j = start;
    while j < text.len() {
        let ch = text[j..].chars().next().expect("index is in range");
        if matches!(ch, '\n' | '\r' | '"' | '\'' | '`' | '<' | '>' | '|') {
            break;
        }
        if ch == ':' && text[j + 1..].starts_with(' ') {
            break;
        }
        j += ch.len_utf8();
    }
    j
}

fn consume_unix_path(text: &str, start: usize) -> usize {
    let mut j = start;
    while j < text.len() {
        let ch = text[j..].chars().next().expect("index is in range");
        if ch.is_whitespace()
            || matches!(
                ch,
                '"' | '\'' | '`' | '<' | '>' | ')' | ']' | '}' | ',' | ';' | ':'
            )
        {
            break;
        }
        j += ch.len_utf8();
    }
    j
}

fn scrub_relative_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let space_len = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        if space_len > 0 {
            out.push_str(&rest[..space_len]);
            rest = &rest[space_len..];
            continue;
        }
        let token_len = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        let token = &rest[..token_len];
        out.push_str(&redact_relative_token(token));
        rest = &rest[token_len..];
    }
    out
}

fn contains_placeholder(token: &str) -> bool {
    PLACEHOLDERS.iter().any(|placeholder| token.contains(*placeholder))
}

fn redact_relative_token(token: &str) -> String {
    if contains_placeholder(token) {
        return token.to_string();
    }
    let (prefix, core, suffix) = split_edge_punctuation(token);
    if core.is_empty() {
        return token.to_string();
    }
    if (core.contains('/') || core.contains('\\'))
        && core.chars().any(|c| c.is_alphabetic())
    {
        format!("{prefix}{PATH}{suffix}")
    } else {
        token.to_string()
    }
}

fn scrub_tokens(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let mut after_bearer = false;
    while !rest.is_empty() {
        let space_len = rest
            .find(|c: char| !c.is_whitespace())
            .unwrap_or(rest.len());
        if space_len > 0 {
            out.push_str(&rest[..space_len]);
            rest = &rest[space_len..];
            continue;
        }
        let token_len = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
        let token = &rest[..token_len];
        let trimmed = token.trim_matches(is_edge_punctuation);
        let is_bearer_word = trimmed.eq_ignore_ascii_case("Bearer");
        out.push_str(&redact_token(token, after_bearer));
        after_bearer = is_bearer_word;
        rest = &rest[token_len..];
    }
    out
}

fn redact_token(token: &str, force_token: bool) -> String {
    if contains_placeholder(token) {
        return token.to_string();
    }
    let (prefix, core, suffix) = split_edge_punctuation(token);
    if core.is_empty() {
        return token.to_string();
    }
    let replacement = if force_token {
        Some(TOKEN)
    } else if (core.contains('/') || core.contains('\\'))
        && core.chars().any(|c| c.is_alphabetic())
    {
        Some(PATH)
    } else if looks_uuid(core) || looks_long_hex(core) {
        Some(ID)
    } else if looks_like_token(core) {
        Some(TOKEN)
    } else if looks_like_ip(core) {
        Some(SERVER)
    } else if looks_like_domain_or_file(core) {
        Some(NAME)
    } else {
        None
    };
    match replacement {
        Some(placeholder) => format!("{prefix}{placeholder}{suffix}"),
        None => token.to_string(),
    }
}

fn is_edge_punctuation(c: char) -> bool {
    matches!(
        c,
        '.' | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '"'
            | '\''
            | '<'
            | '>'
            | '`'
    )
}

fn split_edge_punctuation(token: &str) -> (&str, &str, &str) {
    let mut start = token.len();
    for (i, c) in token.char_indices() {
        if !is_edge_punctuation(c) {
            start = i;
            break;
        }
        if c == '.' {
            let next = token[i + 1..].chars().next();
            if next.is_some_and(|next| next.is_alphanumeric()) {
                start = i;
                break;
            }
        }
    }
    if start == token.len() {
        return ("", "", token);
    }
    let end = token
        .char_indices()
        .rev()
        .find(|(_, c)| !is_edge_punctuation(*c))
        .map_or(start, |(i, c)| i + c.len_utf8());
    let (prefix, rest) = token.split_at(start);
    let (core, suffix) = rest.split_at(end - start);
    (prefix, core, suffix)
}

fn looks_uuid(core: &str) -> bool {
    let bytes = core.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(i, byte)| {
        if matches!(i, 8 | 13 | 18 | 23) {
            *byte == b'-'
        } else {
            byte.is_ascii_hexdigit()
        }
    })
}

fn looks_long_hex(core: &str) -> bool {
    core.len() >= 16 && core.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn looks_like_token(core: &str) -> bool {
    if core.starts_with("ghp_") || core.starts_with("github_pat_") || core.starts_with("sk-") {
        return core.len() >= 12;
    }
    if core.len() < 24 {
        return false;
    }
    let lower = core.to_ascii_lowercase();
    if lower.starts_with("eyj") && core.contains('.') {
        return true;
    }
    if !core
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '=' | '_' | '-' | '.'))
    {
        return false;
    }
    core.chars()
        .any(|ch| ch.is_ascii_digit() || ch.is_ascii_uppercase())
}

fn looks_like_ip(core: &str) -> bool {
    if core.contains(':') {
        let colons = core.chars().filter(|c| *c == ':').count();
        if (colons >= 2 || core.contains('.'))
            && core
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.' || c == '%')
        {
            return true;
        }
    }
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.parse::<u8>().is_ok())
}

fn looks_like_domain_or_file(core: &str) -> bool {
    if !core.contains('.') || !core.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    let stripped = core
        .strip_prefix('v')
        .or_else(|| core.strip_prefix('V'))
        .unwrap_or(core);
    !(!stripped.is_empty() && stripped.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_known_details_wherever_they_appear() {
        let mut redactor = Redactor::new();
        redactor.add_secret("alice@example.com");
        redactor.add_secret("secret-session-token-1234567890");
        redactor.add_secret(r"C:\Users\Alice\OpsDesk Drive");
        redactor.add_server("https://drive.example.com:8443");

        let raw = "Connected as ALICE@example.com to https://drive.example.com:8443/api/v1/nodes \
                   with secret-session-token-1234567890 at C:\\Users\\Alice\\OpsDesk Drive\\note.txt";
        let cleaned = redactor.redact(raw);

        assert!(!cleaned.contains("alice"), "{cleaned}");
        assert!(!cleaned.contains("secret-session"), "{cleaned}");
        assert!(!cleaned.contains("drive.example.com"), "{cleaned}");
        assert!(!cleaned.contains("Users"), "{cleaned}");
        assert!(cleaned.contains("[removed]"), "{cleaned}");
        assert!(cleaned.contains("[server address]"), "{cleaned}");
    }

    #[test]
    fn removes_emails_urls_paths_ids_and_tokens_without_hints() {
        let raw = "me@example.net visited http://127.0.0.1:8080/api/v1/nodes/1b4e9c2a-7d3e-4f5a-9b6c-0123456789ab \
                   from /home/alice/Docs/plan.txt and Docs\\secret.pdf using \
                   Bearer abcdef0123456789 and gh\x70_abcdefghijklmnopqrstuvwxyz0123456789 \
                   hash 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let cleaned = redact(raw);

        for private in [
            "me@example.net",
            "127.0.0.1",
            "8080",
            "1b4e9c2a",
            "alice",
            "plan.txt",
            "secret.pdf",
            "abcdef0123456789",
            "ghp_",
            "0123456789abcdef",
        ] {
            assert!(!cleaned.contains(private), "{private} leaked in {cleaned}");
        }
        assert!(cleaned.contains("[email]"), "{cleaned}");
        assert!(cleaned.contains("[server address]"), "{cleaned}");
        assert!(cleaned.contains("[path]"), "{cleaned}");
        assert!(cleaned.contains("[id]"), "{cleaned}");
        assert!(cleaned.contains("[token]"), "{cleaned}");
    }

    #[test]
    fn removes_field_values_even_when_short_or_quoted() {
        let raw = r#"{"id":"1b4e","node_id":"abc","email":"a@b.co","token":"xyz","name":"plan.txt","path":"C:\\x\\y.txt"}"#;
        let cleaned = redact(raw);

        for private in ["1b4e", "abc", "a@b.co", "xyz", "plan.txt", "x\\\\y"] {
            assert!(!cleaned.contains(private), "{private} leaked in {cleaned}");
        }
        assert!(cleaned.contains(r#""id":"[id]""#), "{cleaned}");
        assert!(cleaned.contains(r#""name":"[name]""#), "{cleaned}");
        assert!(cleaned.contains(r#""email":"[email]""#), "{cleaned}");
    }

    #[test]
    fn log_lines_keep_their_use_and_their_timestamp() {
        let raw = "1766400000 connected C:\\Users\\Alice\\OpsDesk Drive - example.com\n\
                   1766400001 could not upload Docs/plan.txt: the server answered 500: {\"id\":\"1b4e\"}\n\
                   1766400002 could not keep \"C:\\Users\\Alice\\OpsDesk Drive\\big.bin\" on this device: access denied\n\
                   1766400003 Updated plan.txt\n\
                   1766400004 plan.txt was changed in two places; the older one is in its version history";
        let cleaned = redact(raw);

        assert!(cleaned.contains("1766400000 connected [path]"), "{cleaned}");
        assert!(cleaned.contains("1766400001 could not upload [path]: the server answered 500:"), "{cleaned}");
        assert!(cleaned.contains("could not keep [path] on this device: access denied"), "{cleaned}");
        assert!(cleaned.contains("1766400003 Updated [name]"), "{cleaned}");
        assert!(cleaned.contains("1766400004 [name] was changed in two places; the older one is in its version history"), "{cleaned}");
        for private in ["Alice", "plan.txt", "big.bin", "1b4e"] {
            assert!(!cleaned.contains(private), "{private} leaked in {cleaned}");
        }
    }

    #[test]
    fn user_problem_messages_keep_plain_words() {
        let cleaned = redact(
            "Could not upload quarterly-plan.docx. It will be tried again.\n\
             notes.txt belongs to a different account and was left alone.",
        );
        assert_eq!(
            cleaned,
            "Could not upload [name]. It will be tried again.\n\
             [name] belongs to a different account and was left alone."
        );
    }

    #[test]
    fn versions_and_ordinary_words_are_kept() {
        let raw = "OpsDesk Drive app: v0.1.9\nSync program: 0.1.0\nWindows: Microsoft Windows 10.0.26100\nIt will be tried again.";
        assert_eq!(redact(raw), raw);
    }

    #[test]
    fn line_endings_are_preserved() {
        let raw = "Updated one.txt\r\nUpdated two.txt\nlast.txt";
        let cleaned = redact(raw);
        assert!(cleaned.contains("\r\n"), "{cleaned:?}");
        assert!(cleaned.ends_with("[name]"), "{cleaned:?}");
    }

    #[test]
    fn authorization_header_keeps_no_part_of_its_token() {
        for line in [
            "Authorization: Bearer short-token",
            "authorization=Bearer short-token",
            "authorization: Basic dXNlcjpwYXNz",
            r#"{"authorization":"Bearer short-token"}"#,
        ] {
            let cleaned = redact(line);
            assert!(!cleaned.contains("short-token"), "{line} -> {cleaned}");
            assert!(!cleaned.contains("dXNlcjpwYXNz"), "{line} -> {cleaned}");
            assert!(cleaned.contains("[token]"), "{line} -> {cleaned}");
        }
    }

    #[test]
    fn bracketed_values_are_still_checked() {
        let raw = "failed for [1b4e9c2a-7d3e-4f5a-9b6c-0123456789ab] in [Docs/secret.txt]";
        let cleaned = redact(raw);
        for private in ["1b4e9c2a", "Docs", "secret.txt"] {
            assert!(!cleaned.contains(private), "{private} leaked in {cleaned}");
        }
    }

    /// Every line the sync program writes today that carries a name.
    #[test]
    fn no_current_message_lets_a_name_through() {
        for line in [
            "Updated Divorce papers.docx",
            "Added Divorce papers.docx",
            "Moved Divorce papers.docx",
            "Deleted Divorce papers",
            "Hidden Divorce papers",
            "Removed Divorce papers",
            "could not upload Divorce papers 2026/letter.docx: the server refused it",
            r"could not open C:\Users\Sam Jones\OpsDesk Drive\Divorce papers\a.docx: in use",
            r#"could not keep "C:\\Users\\Sam Jones\\Divorce papers" on this device: in use"#,
            r#"could not open "\\Divorce papers\\letter.docx": the server refused it"#,
            r"could not read C:\Users\Sam Jones\Divorce papers: access denied",
            r"connected C:\Users\Sam Jones\OpsDesk Drive",
            "cannot hide Divorce papers/letter.docx: it has changes that are not uploaded yet",
            "Could not upload Divorce papers. It will be tried again.",
            "Divorce papers belongs to a different account and was left alone.",
            "Divorce papers has changes that are not uploaded yet and cannot be hidden.",
        ] {
            for line in [line.to_string(), format!("1766700000 {line}")] {
                let clean = redact(&line);
                for private in ["Divorce", "papers", "letter", "Sam", "Jones"] {
                    assert!(!clean.contains(private), "{line} -> {clean}");
                }
            }
        }
    }
}
