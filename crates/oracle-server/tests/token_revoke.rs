//! Revoking one token, by its value, leaves the seat and its other tokens working (21 Nov 2026: rotating the tokens an
//! attacker read needs a new token minted and the old one revoked, without revoking the seat itself).
use ed25519_dalek::SigningKey;
use oracle_proto::{pubkey_hex, KeyAction, KeyEvent};
use oracle_server::store::{Scope, Store};

#[test]
fn one_token_is_revoked_by_its_value_and_the_seat_keeps_its_others() {
    let sk = |n: u8| SigningKey::from_bytes(&[n; 32]);
    let store = Store::memory().unwrap();
    store.init_owner("blaze", &pubkey_hex(&sk(1)), 1).unwrap();
    store.apply_key_event(&KeyEvent::sign(&sk(1), "blaze", KeyAction::Add, "rocky", &pubkey_hex(&sk(2)), 2), 2).unwrap();
    let old = store.mint_token("rocky", Scope::Write, "edge", 3).unwrap();
    let new = store.mint_token("rocky", Scope::Write, "edge", 4).unwrap();
    assert!(!store.revoke_token("blaze", &old, 5).unwrap(), "a token is revoked only under its own seat");
    assert!(store.authenticate(&old).is_ok(), "the wrong seat changed nothing");
    assert!(store.revoke_token("rocky", &old, 5).unwrap());
    assert!(store.authenticate(&old).is_err(), "the revoked token no longer signs in");
    assert_eq!(store.authenticate(&new).unwrap().handle, "rocky", "the seat and its new token still work");
    assert!(!store.revoke_token("rocky", &old, 6).unwrap(), "revoking twice is a no-op, not an error");
}
