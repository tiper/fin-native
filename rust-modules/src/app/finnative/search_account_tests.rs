use super::*;

/// The Search catalog lane asks plex.tv as `SearchInput::account`, and the scope line then names
/// Plex. An alternative backend's sign-in stores a marker where the plex.tv credential would be, so
/// its search is handed no account.
#[test]
fn search_has_no_plex_account_on_an_alternative_backend() {
    if !plx_base::testlock::fresh_process(module_path!(), "search_has_no_plex_account_on_an_alternative_backend") {
        return;
    }
    let account = plx_data::watchlist::WatchlistInput::for_test(1).auth().cloned();
    let capture = StoreSessionCapture { profile_generation: 1, account, ..Default::default() };
    let keys = plx_plex::plex::ClientKeys::default();
    assert!(capture.search_input(&keys).account.is_some(), "premise: Plex searches its catalog");

    struct Server;
    impl plx_plex::plex::backend::Backend for Server {}
    plx_plex::plex::backend::install(Box::new(Server));
    assert!(capture.search_input(&keys).account.is_none());
}
