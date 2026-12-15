//! FinNative's *Add user* row on the account menu, pinned here so PlxNative's account menu tests keep
//! their own tables. The one thing those tests still carry is the `add_user` field of an
//! `AccountInputs` literal (the text-fit sweep's), which the compiler requires.

use super::*;

/// *Add user* comes after the rows that lead somewhere and before the rule over *Sign out*, is
/// offered only signed in, and on Plex (no alternative backend installed) never is.
#[test]
fn add_user_follows_the_rows_that_lead_somewhere_and_only_signed_in() {
    let s = local(Session { account_token: "acct".into(), ..Default::default() });
    assert!(!rows_of(&s.account(None), false).contains(&Action::AddUser), "no backend, no row");
    let inputs = AccountInputs { add_user: true, ..AccountInputs::of(&s.account(None), false) };
    assert_eq!(ids(account_form(&inputs).1), [Action::ChangeProfile, Action::Settings, Action::AddUser, Action::SignOut]);
    let out = AccountInputs::of(&Session::default().account(None), false);
    assert!(!out.add_user, "signed out, nobody is added beside anyone");
}

/// The row leads to the sign-in (a chevron), ends nothing (not destructive) and keeps its focus key
/// and accessibility name; a merge that brings an upstream row onto either fails here.
#[test]
fn add_user_leads_to_the_sign_in_and_keeps_its_key_and_name() {
    let s = local(Session { account_token: "acct".into(), ..Default::default() });
    let inputs = AccountInputs { add_user: true, lab: true, ..AccountInputs::of(&s.account(None), false) };
    let mut t = FormTable::<Action, Action, Infallible>::new(crate::registry::BAND);
    t.set(account_form(&inputs).1, None);
    let i = (0..t.table.n_rows() as usize).find(|&i| t.id_at(i) == Some(&Action::AddUser)).expect("the row is offered");
    let row = &t.table.sections[0].rows[i];
    assert_eq!(row.label, label(Action::AddUser));
    assert!(row.ticon.is_some() && !row.destructive, "it leads to the sign-in, and ends nothing");
    assert_eq!(t.id_at(t.table.n_rows() as usize - 1).copied(), Some(Action::SignOut), "Sign out stays last");
    for lab in [false, true] {
        let inputs = AccountInputs { add_user: true, lab, ..AccountInputs::of(&s.account(None), false) };
        let mut t = FormTable::<Action, Action, Infallible>::new(crate::registry::BAND);
        t.set(account_form(&inputs).1, None);
        let n = t.table.n_rows() as usize;
        assert!(t.id_at(n - 2).is_none(), "lab={lab}: a separator, not Add user, sits above Sign out");
        assert_eq!(t.id_at(n - 3).copied(), Some(Action::AddUser), "lab={lab}: Add user closes the rows above it");
    }
    assert_eq!((Action::AddUser.key().0, Action::AddUser.a11y()), (100, Some("add_user")));
    for up in [Action::ChangeProfile, Action::WatchParty, Action::SignIn, Action::SignOut, Action::Settings, Action::SendDiagnostics, Action::Extension(0)] {
        assert_ne!(up.key(), Action::AddUser.key(), "{up:?} shares Add user's key");
        assert_ne!(up.a11y(), Action::AddUser.a11y(), "{up:?} shares Add user's name");
    }
}

/// *Add user* is the sign-in that keeps the saved session: the request the loop performs.
#[test]
fn add_user_asks_the_loop_for_a_sign_in() {
    let mut menu = AccountMenuScreen::new(EntryId(0));
    let mut out = Vec::new();
    let mut present = plx_machine::present::Present::new();
    let mut fx = Effects::<MenuHost>::new(&mut out, plx_machine::machine::MachineId::Session, &mut present);
    menu.run(Out::Picked(Action::AddUser), &mut fx);
    assert!(out.iter().any(|st| matches!(&st.fx, Fx::App(AppFx::Loop(LoopReq::AccountSignIn)))), "Add user asks for a sign-in");
}
