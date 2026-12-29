//! The Search catalog lane at the `Bridge` seam (discussion #1659): the plex.tv identity the Search
//! step is handed comes from the store-session capture, and the one job a settled query emits
//! leaves through the Search drain to the runner, a `Direct` kind of the Search store, parked by the
//! test runner. No catalog job is run here: its body would ask plex.tv.

use super::*;
use plx_data::stores::{Admission, StoreJob};

fn catalog_jobs(jobs: &[StoreJob]) -> Vec<&StoreJob> {
    jobs.iter().filter(|job| matches!(job, StoreJob::SearchCatalog(..))).collect()
}

/// A query typed and settled on this Bridge, the jobs its pumps parked taken back.
fn settle_a_query(rig: &mut Bridge<'_>) -> Vec<StoreJob> {
    // the first pump observes the profile and the roster; the query comes after it
    rig.search_pump(0.0);
    rig.search_run(plx_data::stores::search::SearchCmd::SetQuery("wallace".into()));
    rig.search_pump(0.3);
    rig.take_held_store_jobs_for_test()
}

#[test]
fn a_settled_query_asks_the_catalog_once_as_the_seated_plex_tv_account() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    plx_plex::plex::register_for_test("search-catalog-bridge", "127.0.0.1", 9, "t", "c-search-catalog-bridge");
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut rig = owner.bridge();
    rig.seat_watchlist_account_for_test(true);
    let jobs = settle_a_query(&mut rig);
    let catalog = catalog_jobs(&jobs);
    assert_eq!(catalog.len(), 1, "one catalog job beside the server's: {jobs:?}");
    assert_eq!(catalog[0].admission(), Admission::Direct, "never taped");
    assert_eq!(catalog[0].store(), StoreId::Search, "drained with the Search store's jobs");
    assert!(jobs.iter().any(|job| matches!(job, StoreJob::Search(..))), "the server is asked as before");
    rig.search_pump(0.016);
    assert!(catalog_jobs(&rig.take_held_store_jobs_for_test()).is_empty(), "asked once for the query");
    rig.assert_no_store_jobs_left_for_test();
    drop(rig);
    drop(owner);
    plx_plex::plex::reset_servers_for_test();
}

#[test]
fn a_profile_without_a_plex_tv_credential_asks_no_catalog() {
    let _serial = plx_base::testlock::serial();
    plx_plex::plex::reset_servers_for_test();
    plx_plex::plex::register_for_test("search-catalog-bridge", "127.0.0.1", 9, "t", "c-search-catalog-bridge");
    let mut owner = crate::app::runtime_owners::Harness::new(|| 0);
    let mut rig = owner.bridge();
    rig.seat_watchlist_account_for_test(false);
    let jobs = settle_a_query(&mut rig);
    assert!(catalog_jobs(&jobs).is_empty(), "no account, no catalog read: {jobs:?}");
    assert!(jobs.iter().any(|job| matches!(job, StoreJob::Search(..))), "the server is still asked");
    drop(rig);
    drop(owner);
    plx_plex::plex::reset_servers_for_test();
}
