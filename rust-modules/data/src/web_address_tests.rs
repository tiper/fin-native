use super::*;

#[test]
fn a_base_address_is_trimmed_and_loses_its_trailing_slashes() {
    for (typed, url, host, secure) in [
        ("https://relay.example.com", "https://relay.example.com", "relay.example.com", true),
        ("  HTTPS://relay.example.com// ", "https://relay.example.com", "relay.example.com", true),
        ("https://example.com:8443/owp/", "https://example.com:8443/owp", "example.com", true),
        ("https://[2001:db8::1]:8443", "https://[2001:db8::1]:8443", "2001:db8::1", true),
        ("http://192.168.1.20:8080/", "http://192.168.1.20:8080", "192.168.1.20", false),
    ] {
        let read = base(typed).unwrap_or_else(|why| panic!("{typed:?}: {why:?}"));
        assert_eq!((read.url(), read.host(), read.secure()), (url, host, secure));
        assert_eq!(base(read.url()), Ok(read.clone()), "what is stored reads back as itself");
    }
}

#[test]
fn a_base_address_is_refused_for_each_way_it_cannot_carry_a_path() {
    for (typed, why) in [
        ("", WebAddressError::Form),
        ("relay.example.com", WebAddressError::Form),
        ("wss://relay.example.com", WebAddressError::Form),
        ("gh:owner/repo", WebAddressError::Form),
        ("https://relay.example.com?room=1", WebAddressError::Form),
        ("https://relay.example.com/#x", WebAddressError::Form),
        ("https://", WebAddressError::NoHost),
        ("https:///", WebAddressError::NoHost),
        ("https://user:pass@relay.example.com", WebAddressError::Userinfo),
        ("https://relay.example.com:0", WebAddressError::BadPort),
        ("https://relay example.com", WebAddressError::Malformed),
        ("http://relay.example.com", WebAddressError::HttpNotPrivate),
        ("http://127.0.0.1:8080", WebAddressError::HttpNotPrivate),
        ("http://100.64.0.1:8080", WebAddressError::HttpNotPrivate),
    ] {
        assert_eq!(base(typed), Err(why), "{typed:?}");
    }
    let long = format!("https://example.com/{}", "a".repeat(ADDRESS_LEN_LIMIT));
    assert_eq!(base(&long), Err(WebAddressError::Form));
}
