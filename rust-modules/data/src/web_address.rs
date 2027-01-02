use std::net::Ipv4Addr;

/// The longest address the parser reads. A typed address is input, not content, and an unbounded
/// string is never handed to a URL builder; browsers and servers settle on this length too.
pub const ADDRESS_LEN_LIMIT: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebAddress {
    url: String,
    host: String,
    secure: bool,
}

impl WebAddress {
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn secure(&self) -> bool {
        self.secure
    }

    pub fn into_parts(self) -> (String, String) {
        (self.url, self.host)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebAddressError {
    Form,
    Malformed,
    NoHost,
    Userinfo,
    BadPort,
    HttpNotPrivate,
}

pub fn base(text: &str) -> Result<WebAddress, WebAddressError> {
    let text = text.trim();
    let (rest, secure) = match (strip_scheme(text, "https://"), strip_scheme(text, "http://")) {
        (Some(rest), _) => (rest, true),
        (None, Some(rest)) => (rest, false),
        (None, None) => return Err(WebAddressError::Form),
    };
    if text.len() > ADDRESS_LEN_LIMIT || rest.contains(['?', '#']) {
        return Err(WebAddressError::Form);
    }
    web(rest.trim_end_matches('/'), secure)
}

/// `text` after `scheme`, when it begins with it in any case. The scheme is ASCII, so a byte slice
/// at its length is always on a character boundary of a match.
pub(crate) fn strip_scheme<'a>(text: &'a str, scheme: &str) -> Option<&'a str> {
    let head = text.as_bytes().get(..scheme.len())?;
    head.eq_ignore_ascii_case(scheme.as_bytes()).then(|| &text[scheme.len()..])
}

/// `rest` is what follows `https://` (`secure`) or `http://`: `authority[/path][?query][#fragment]`.
pub(crate) fn web(rest: &str, secure: bool) -> Result<WebAddress, WebAddressError> {
    if !rest.bytes().all(url_byte) || !percent_escapes_whole(rest) {
        return Err(WebAddressError::Malformed);
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.contains('@') {
        return Err(WebAddressError::Userinfo);
    }
    let (host, port) = split_port(authority)?;
    if host.is_empty() {
        return Err(WebAddressError::NoHost);
    }
    if let Some(port) = port {
        if !port_in_range(port) {
            return Err(WebAddressError::BadPort);
        }
    }
    if secure {
        if !host_name(host) && !ipv6_literal(host) {
            return Err(WebAddressError::Malformed);
        }
        return Ok(WebAddress { url: format!("https://{rest}"), host: bare(host).to_owned(), secure });
    }
    match host.parse::<Ipv4Addr>() {
        Ok(ip) if ip.is_private() => {
            Ok(WebAddress { url: format!("http://{rest}"), host: host.to_owned(), secure })
        }
        _ => Err(WebAddressError::HttpNotPrivate),
    }
}

/// The bytes a URL is written with: unreserved and reserved ASCII and `%`. A space, a control, `\`,
/// a quote, `<`, `>`, `{`, `}`, `|`, `^`, a backtick and every non-ASCII byte are outside it.
fn url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'.' | b'_' | b'~' | b':' | b'/' | b'?' | b'#' | b'[' | b']' | b'@' | b'!' | b'$' | b'&' | b'\''
                | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'=' | b'%'
        )
}

/// Every `%` is followed by two hex digits.
fn percent_escapes_whole(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(i, &b)| {
        b != b'%' || bytes.get(i + 1..i + 3).is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit))
    })
}

/// `authority` as `(host, port digits)`. A bracketed IPv6 literal keeps its brackets in the host.
fn split_port(authority: &str) -> Result<(&str, Option<&str>), WebAddressError> {
    if authority.starts_with('[') {
        let close = authority.find(']').ok_or(WebAddressError::Malformed)?;
        let host = &authority[..=close];
        return match &authority[close + 1..] {
            "" => Ok((host, None)),
            tail => tail.strip_prefix(':').map(|port| (host, Some(port))).ok_or(WebAddressError::Malformed),
        };
    }
    Ok(match authority.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    })
}

fn port_in_range(digits: &str) -> bool {
    !digits.is_empty()
        && digits.len() <= 5
        && digits.bytes().all(|b| b.is_ascii_digit())
        && digits.parse::<u32>().is_ok_and(|port| (1..=65535).contains(&port))
}

/// A registered name or dotted IPv4: ASCII letters, digits and hyphens in dot-separated labels, none
/// empty and none starting or ending with a hyphen.
fn host_name(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

/// A bracketed IPv6 literal that `std` reads as one.
fn ipv6_literal(host: &str) -> bool {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .is_some_and(|inner| inner.parse::<std::net::Ipv6Addr>().is_ok())
}

/// `host` without the brackets of an IPv6 literal.
fn bare(host: &str) -> &str {
    host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host)
}

#[cfg(test)]
#[path = "web_address_tests.rs"]
mod tests;
