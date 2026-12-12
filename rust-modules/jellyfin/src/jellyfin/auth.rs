//! The `Authorization` header Jellyfin expects on every request.
//!
//! ```text
//! Authorization: MediaBrowser Client="FinNative", Device="LG webOS TV", DeviceId="…", Version="0.1.0"
//! Authorization: MediaBrowser Device="LG webOS TV", Version="0.1.0", Token="…"
//! ```
//!
//! The first goes out until a user signs in: `Client`, `Device` and `DeviceId` are how the server
//! lists this client under Dashboard → Devices and Activity, and `DeviceId` ties a Quick Connect
//! request and the token it yields to this install, so it must stay the same across launches.
//!
//! The second goes out signed in. It leaves `Client` and `DeviceId` to the server, which takes them
//! from what it recorded with the token at sign-in. The server files each request under the
//! session of its `Client` and `DeviceId`, and the socket, which carries only the token, under the
//! recorded ones: naming them here would split the two for a token from an older install or app
//! name, and what the server pushes about a request (a SyncPlay group joined, a remote command)
//! would go to a session with no socket. Never add them back. The client-built stream address and
//! the stop of its conversion still name this install's `DeviceId` in their query: the server
//! matches the one to the other by it, not by the session.

/// The identity this install presents to a server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientIdentity {
    pub client: String,
    pub device: String,
    pub device_id: String,
    pub version: String,
}

impl ClientIdentity {
    /// The header value: this install's identity, or, with `token`, the token and the device's name
    /// and version (the server keeps the rest from the token's sign-in).
    pub fn header(&self, token: Option<&str>) -> String {
        let (device, version) = (quote(&self.device), quote(&self.version));
        match token.filter(|t| !t.is_empty()) {
            Some(t) => format!("MediaBrowser Device=\"{device}\", Version=\"{version}\", Token=\"{}\"", quote(t)),
            None => format!(
                "MediaBrowser Client=\"{}\", Device=\"{device}\", DeviceId=\"{}\", Version=\"{version}\"",
                quote(&self.client),
                quote(&self.device_id),
            ),
        }
    }
}

/// A header parameter value: the server reads each one between double quotes and URL-decodes it,
/// so a quote, comma or non-ASCII character in a device name is percent-encoded.
fn quote(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            0x20..=0x7e if !matches!(b, b'"' | b',' | b'%' | b'=') => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> ClientIdentity {
        ClientIdentity {
            client: "FinNative".into(),
            device: "LG webOS TV".into(),
            device_id: "abc123".into(),
            version: "0.1.0".into(),
        }
    }

    #[test]
    fn header_without_and_with_a_token() {
        assert_eq!(
            id().header(None),
            r#"MediaBrowser Client="FinNative", Device="LG webOS TV", DeviceId="abc123", Version="0.1.0""#
        );
        assert_eq!(id().header(Some("tok")), r#"MediaBrowser Device="LG webOS TV", Version="0.1.0", Token="tok""#);
        assert_eq!(id().header(Some("")), id().header(None), "an empty token is no token");
    }

    #[test]
    fn values_that_would_break_the_header_are_encoded() {
        let mut i = id();
        i.device = "Living Room TV".into();
        let h = i.header(None);
        assert!(h.contains(r#"Device="Living Room TV""#), "{h}");
    }
}
