//! The v2 capability matrix: what a caller with given device properties may do on this device.
use octo_net::access::{Action, Caller, PrivateAccess, authorize};
use octo_net::membership::Trust;

const ACTIONS: [Action; 7] = [
    Action::ReadPublic,
    Action::ChangePublic,
    Action::RunAgent,
    Action::ReadPrivate,
    Action::ChangePrivate,
    Action::Manage,
    Action::RemoteShell,
];

#[test]
fn v2_capability_matrix() {
    use PrivateAccess::{Full, None, Stores};
    // private, manages, agents => ReadPublic, ChangePublic, RunAgent, ReadPrivate, ChangePrivate, Manage, RemoteShell
    #[rustfmt::skip]
    let table: [(PrivateAccess, bool, bool, [bool; 7]); 12] = [
        // A managed device requests nothing from the others.
        (None,   false, false, [false, false, false, false, false, false, false]),
        (None,   false, true,  [false, false, false, false, false, false, false]),
        (Stores, false, false, [false, false, false, false, false, false, false]),
        (Stores, false, true,  [false, false, false, false, false, false, false]),
        (Full,   false, false, [false, false, false, false, false, false, false]),
        (Full,   false, true,  [false, false, false, false, false, false, false]),
        // A managing device sees Public; Private and management need full access.
        (None,   true,  false, [true,  true,  false, false, false, false, false]),
        (None,   true,  true,  [true,  true,  true,  false, false, false, false]),
        // Storing sealed copies grants no reading.
        (Stores, true,  false, [true,  true,  false, false, false, false, false]),
        (Stores, true,  true,  [true,  true,  true,  false, false, false, false]),
        (Full,   true,  false, [true,  true,  false, true,  true,  true,  true ]),
        (Full,   true,  true,  [true,  true,  true,  true,  true,  true,  true ]),
    ];
    for (private, manages, agents, expected) in table {
        let caller = Caller {
            private,
            manages,
            agents,
        };
        for (action, want) in ACTIONS.into_iter().zip(expected) {
            assert_eq!(authorize(caller, action), want, "{caller:?} {action:?}");
        }
    }
}

#[test]
fn todays_trust_maps_to_managing_devices() {
    let full = Caller::from_trust(Trust::Full, false);
    assert_eq!(full.private, PrivateAccess::Full);
    assert!(full.manages && !full.agents);
    let public = Caller::from_trust(Trust::Public, true);
    assert_eq!(public.private, PrivateAccess::None);
    assert!(public.manages && public.agents);
}

#[test]
fn this_device_may_do_everything() {
    for action in ACTIONS {
        assert!(authorize(Caller::LOCAL, action), "{action:?}");
    }
}
