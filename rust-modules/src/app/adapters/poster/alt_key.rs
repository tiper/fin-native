//! FinNative: the disk-cache identity of an alternative backend's image request. Upstream's
//! `imgcache::classify` knows only Plex's `/photo/:/transcode`, so Jellyfin's
//! `/Items/{id}/Images/{kind}?tag=..&fillWidth=..` would never reach the disk tier. The request
//! carries no credential (the token travels in a header), and the image tag in it changes when the
//! artwork does, so the whole request is the identity. A TMDB poster (a Filmography title the
//! library does not hold) is an address whose path names its picture, so it is its own identity.
//!
//! Upstream's `poster.rs` names this module at three seams only: [`classify`] in place of
//! `imgcache::classify` where `load_art` and `refetch_art` name a source on disk, and
//! [`survives_grant`] beside the slot lookup's grant check.

use plx_os::imgcache::{classify_baked, DiskKey};

const KIND: &str = "alt-image";

/// The disk-cache identity of `built_key`: upstream's own (`imgcache::classify`, a Plex transcode)
/// first, else an alternative backend's image request.
pub(super) fn classify(namespace: &str, built_key: &str) -> Option<DiskKey> {
    plx_os::imgcache::classify(namespace, built_key).or_else(|| disk_key(namespace, built_key))
}

/// A Jellyfin user's picture (`/Users/<id>/Images/Primary`) belongs to no grant: the roster shows
/// every profile's tile, and a switch's revocation must not blank them while the new one loads.
pub(super) fn survives_grant(key: &str) -> bool {
    plx_plex::plex::backend::active().is_some_and(|b| b.art_outlives_grant(key))
}

fn disk_key(namespace: &str, built_key: &str) -> Option<DiskKey> {
    if !plx_plex::plex::alt_installed() {
        return None;
    }
    key_of(namespace, built_key)
}

fn key_of(namespace: &str, built_key: &str) -> Option<DiskKey> {
    if plx_jellyfin::jellyfin::tmdb::is_image(built_key) {
        return classify_baked(namespace, KIND, built_key, "-", 1, 1);
    }
    let (path, query) = built_key.split_once('?').unwrap_or((built_key, "-"));
    if !path.contains("/Images/") {
        return None;
    }
    classify_baked(namespace, KIND, path, query, 1, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NS: &str = "machine:abc";

    #[test]
    fn an_image_request_is_keyed_by_its_whole_request() {
        let a = key_of(NS, "/Items/i1/Images/Primary?quality=90&tag=t1&fillWidth=300");
        assert!(a.is_some());
        assert_eq!(a, key_of(NS, "/Items/i1/Images/Primary?quality=90&tag=t1&fillWidth=300"));
        assert_ne!(a, key_of(NS, "/Items/i1/Images/Primary?quality=90&tag=t2&fillWidth=300"), "new tag");
        assert_ne!(a, key_of(NS, "/Items/i1/Images/Primary?quality=90&tag=t1&fillWidth=600"), "new size");
        assert_ne!(a, key_of("machine:other", "/Items/i1/Images/Primary?quality=90&tag=t1&fillWidth=300"));
    }

    /// A source fetched again for a composite replaces the stale one on disk, under the key
    /// `load_art` reads it by. An installed backend stays installed, so a process of its own runs
    /// this.
    #[test]
    fn a_refetched_image_is_filed_where_the_next_load_reads_it() {
        const CHILD_ENV: &str = "PLX_ALT_REFETCH_CHILD";
        if std::env::var_os(CHILD_ENV).is_none() {
            let module = module_path!().split_once("::").unwrap().1;
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &format!("{module}::a_refetched_image_is_filed_where_the_next_load_reads_it")])
                .env(CHILD_ENV, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains("1 passed"), "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }
        struct Server;
        impl plx_plex::plex::backend::Backend for Server {
            fn fetch_art(&self, _path: &str) -> Option<plx_plex::plex::ArtFetch> {
                Some(plx_plex::plex::ArtFetch::Bytes(b"fresh".to_vec()))
            }
        }
        plx_plex::plex::backend::install(Box::new(Server));
        let (_guard, srv, _) = super::super::tests::one_server();
        let client = plx_plex::plex::client_for(srv).unwrap();
        let request = "/Items/refetched/Images/Primary?tag=t1";
        let (gen, key) = (plx_os::imgcache::generation(), classify(&super::super::disk_namespace(client), request).unwrap());
        plx_os::imgcache::remove_at(gen, &key);
        let art = super::super::refetch_art(client, srv, request, gen, || true, |b| Some(b.to_vec()));
        assert_eq!(art.as_deref(), Some(&b"fresh"[..]));
        let filed = plx_os::imgcache::read_at(gen, &key).map(|c| c.bytes);
        plx_os::imgcache::remove_at(gen, &key);
        assert_eq!(filed.as_deref(), Some(&b"fresh"[..]));
    }

    /// A Plex transcode keeps upstream's own identity, whatever backend is installed.
    #[test]
    fn a_plex_transcode_keeps_upstreams_identity() {
        let plex = "/photo/:/transcode?width=300&height=450&url=%2Flibrary%2Fmetadata%2F1%2Fthumb%2F2";
        assert!(plx_os::imgcache::classify(NS, plex).is_some(), "premise: upstream keys it");
        assert_eq!(classify(NS, plex), plx_os::imgcache::classify(NS, plex));
    }

    #[test]
    fn only_image_requests_get_a_key() {
        assert!(key_of(NS, "/Videos/v/Trickplay/320/0.jpg").is_none());
        assert!(key_of(NS, "").is_none());
        assert!(key_of(NS, "/Items/i1/Images/Backdrop").is_some(), "a request without a query");
        let poster = key_of(NS, "https://image.tmdb.org/t/p/w342/x.jpg");
        assert!(poster.is_some(), "a TMDB poster");
        assert_ne!(poster, key_of(NS, "https://image.tmdb.org/t/p/w500/x.jpg"), "new size");
    }
}
