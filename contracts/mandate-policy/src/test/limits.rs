//! Mandate expiry and per-recipient budgets (`set_limits`), through the real account.

extern crate std;

use soroban_sdk::{
    testutils::{Address as _, Events},
    vec, Address, BytesN, Env, Vec,
};

use super::helpers::{contract_fn, params, to_scval, Wallet, OWNER_RULE, UNIT};
use crate::{
    errors::MandateError,
    types::{RecipientLimit, MAX_RECIPIENT_LIMITS, NO_EXPIRY},
};

fn hash(e: &Env, b: u8) -> BytesN<32> {
    BytesN::from_array(e, &[b; 32])
}

fn limit(to: &Address, budget: i128) -> RecipientLimit {
    RecipientLimit {
        to: to.clone(),
        budget,
    }
}

fn set_limits_inv(
    w: &Wallet,
    until: u32,
    limits: &Vec<RecipientLimit>,
    h: &BytesN<32>,
) -> soroban_sdk::xdr::SorobanAuthorizedInvocation {
    contract_fn(
        &w.policy,
        "set_limits",
        std::vec![
            to_scval(&w.e, w.account.clone()),
            to_scval(&w.e, w.pay_rule),
            to_scval(&w.e, until),
            to_scval(&w.e, limits.clone()),
            to_scval(&w.e, h.clone()),
        ],
    )
}

/// `set_limits` signed by the owner's key, like the web app does with the passkey.
fn owner_set_limits(w: &Wallet, until: u32, limits: Vec<RecipientLimit>) {
    let h = hash(&w.e, 9);
    w.as_owner(set_limits_inv(w, until, &limits, &h), 1, || {
        w.policy_client()
            .set_limits(&w.account, &w.pay_rule, &until, &limits, &h)
    });
}

fn try_set_limits(w: &Wallet, until: u32, limits: Vec<RecipientLimit>) -> Result<(), MandateError> {
    w.e.mock_all_auths();
    let r =
        w.policy_client()
            .try_set_limits(&w.account, &w.pay_rule, &until, &limits, &hash(&w.e, 9));
    w.e.set_auths(&[]);
    match r {
        Ok(_) => Ok(()),
        Err(Ok(err)) => Err(MandateError::try_from(err).unwrap()),
        Err(Err(_)) => panic!("unexpected invoke error"),
    }
}

#[test]
fn new_mandates_have_no_expiry_and_no_recipient_limits() {
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let m = w.policy_client().get_mandate(&w.account, &w.pay_rule);
    assert_eq!(m.valid_until_ledger, NO_EXPIRY);
    assert!(m.recipient_limits.is_empty());
}

#[test]
fn agent_can_pay_through_the_expiry_ledger_and_not_after() {
    let w = Wallet::new(5 * UNIT, 100_000, 2 * UNIT);
    let to = Address::generate(&w.e);
    let until = w.e.ledger().sequence() + 50;
    owner_set_limits(&w, until, Vec::new(&w.e));

    assert!(w.agent_pay(&to, UNIT));
    w.advance(50); // now exactly on the expiry ledger
    assert!(w.agent_pay(&to, UNIT));
    assert_eq!(
        w.policy_client().remaining_budget(&w.account, &w.pay_rule),
        3 * UNIT
    );

    w.advance(1); // one ledger past
    assert!(!w.agent_pay(&to, UNIT));
    assert_eq!(w.balance(&to), 2 * UNIT);
    assert_eq!(
        w.policy_client().remaining_budget(&w.account, &w.pay_rule),
        0
    );
    assert_eq!(
        w.policy_client()
            .remaining_for(&w.account, &w.pay_rule, &to),
        0
    );

    // the owner extends the mandate and the agent can pay again
    owner_set_limits(&w, w.e.ledger().sequence() + 10, Vec::new(&w.e));
    assert!(w.agent_pay(&to, UNIT));
    // and 0 removes the expiry
    owner_set_limits(&w, NO_EXPIRY, Vec::new(&w.e));
    w.advance(10_000);
    assert!(w.agent_pay(&to, UNIT));
}

#[test]
fn expiry_must_be_in_the_future() {
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let now = w.e.ledger().sequence();
    assert_eq!(
        try_set_limits(&w, now, Vec::new(&w.e)),
        Err(MandateError::InvalidParams)
    );
    assert_eq!(
        try_set_limits(&w, now - 1, Vec::new(&w.e)),
        Err(MandateError::InvalidParams)
    );
    assert_eq!(try_set_limits(&w, now + 1, Vec::new(&w.e)), Ok(()));
}

#[test]
fn a_recipient_limit_caps_that_recipient_and_leaves_the_rest_of_the_budget() {
    let w = Wallet::new(10 * UNIT, 1_000, 2 * UNIT);
    let capped = Address::generate(&w.e);
    let other = Address::generate(&w.e);
    owner_set_limits(&w, NO_EXPIRY, vec![&w.e, limit(&capped, 3 * UNIT)]);

    assert_eq!(
        w.policy_client()
            .remaining_for(&w.account, &w.pay_rule, &capped),
        3 * UNIT
    );
    assert!(w.agent_pay(&capped, 2 * UNIT));
    assert!(w.agent_pay(&capped, UNIT));
    // the capped recipient's own budget is used up...
    assert!(!w.agent_pay(&capped, 1));
    assert_eq!(w.balance(&capped), 3 * UNIT);
    assert_eq!(
        w.policy_client()
            .remaining_for(&w.account, &w.pay_rule, &capped),
        0
    );
    // ...while everyone else still has the rest of the mandate budget
    assert_eq!(
        w.policy_client()
            .remaining_for(&w.account, &w.pay_rule, &other),
        7 * UNIT
    );
    assert!(w.agent_pay(&other, 2 * UNIT));
    assert_eq!(
        w.policy_client().remaining_budget(&w.account, &w.pay_rule),
        5 * UNIT
    );
}

#[test]
fn the_mandate_budget_still_applies_to_a_limited_recipient() {
    let w = Wallet::new(4 * UNIT, 1_000, 2 * UNIT);
    let capped = Address::generate(&w.e);
    let other = Address::generate(&w.e);
    owner_set_limits(&w, NO_EXPIRY, vec![&w.e, limit(&capped, 4 * UNIT)]);
    assert!(w.agent_pay(&other, 2 * UNIT));
    assert!(w.agent_pay(&other, 2 * UNIT));
    // the recipient's own budget has room, the mandate budget doesn't
    assert!(!w.agent_pay(&capped, UNIT));
    assert_eq!(
        w.policy_client()
            .remaining_for(&w.account, &w.pay_rule, &capped),
        0
    );
    // and the failed payment recorded nothing against the recipient
    let m = w.policy_client().get_mandate(&w.account, &w.pay_rule);
    let rl = m.recipient_limits.get(0).unwrap();
    assert_eq!(rl.buckets.iter().map(|b| b.amount).sum::<i128>(), 0);
}

#[test]
fn a_recipient_budget_rolls_over_with_the_period() {
    let w = Wallet::new(10 * UNIT, 800, 2 * UNIT);
    let capped = Address::generate(&w.e);
    owner_set_limits(&w, NO_EXPIRY, vec![&w.e, limit(&capped, 2 * UNIT)]);
    assert!(w.agent_pay(&capped, 2 * UNIT));
    assert!(!w.agent_pay(&capped, UNIT));
    w.advance(900); // a full period plus a bucket later
    assert!(w.agent_pay(&capped, 2 * UNIT));
}

#[test]
fn changing_limits_keeps_spend_for_recipients_that_stay() {
    let w = Wallet::new(10 * UNIT, 1_000, 2 * UNIT);
    let a = Address::generate(&w.e);
    let b = Address::generate(&w.e);
    owner_set_limits(&w, NO_EXPIRY, vec![&w.e, limit(&a, 3 * UNIT)]);
    assert!(w.agent_pay(&a, 2 * UNIT));

    // raise a's limit and add b: a keeps its 2 already paid
    owner_set_limits(
        &w,
        NO_EXPIRY,
        vec![&w.e, limit(&b, UNIT), limit(&a, 4 * UNIT)],
    );
    assert_eq!(
        w.policy_client().remaining_for(&w.account, &w.pay_rule, &a),
        2 * UNIT
    );
    assert_eq!(
        w.policy_client().remaining_for(&w.account, &w.pay_rule, &b),
        UNIT
    );
    let m = w.policy_client().get_mandate(&w.account, &w.pay_rule);
    assert_eq!(m.mandate_hash, hash(&w.e, 9));

    // removing all limits leaves only the mandate budget
    owner_set_limits(&w, NO_EXPIRY, Vec::new(&w.e));
    assert_eq!(
        w.policy_client().remaining_for(&w.account, &w.pay_rule, &b),
        8 * UNIT
    );
}

#[test]
fn recipient_limits_are_validated() {
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let a = Address::generate(&w.e);
    let e = &w.e;
    let bad = [
        vec![e, limit(&a, 0)],
        vec![e, limit(&a, -1)],
        vec![e, limit(&a, 5 * UNIT + 1)],
        vec![e, limit(&a, UNIT), limit(&a, 2 * UNIT)],
    ];
    for limits in bad {
        assert_eq!(
            try_set_limits(&w, NO_EXPIRY, limits),
            Err(MandateError::InvalidParams)
        );
    }
    let mut too_many = Vec::new(e);
    for _ in 0..=MAX_RECIPIENT_LIMITS {
        too_many.push_back(limit(&Address::generate(e), UNIT));
    }
    assert_eq!(
        try_set_limits(&w, NO_EXPIRY, too_many),
        Err(MandateError::InvalidParams)
    );
    let mut max = Vec::new(e);
    for _ in 0..MAX_RECIPIENT_LIMITS {
        max.push_back(limit(&Address::generate(e), UNIT));
    }
    assert_eq!(try_set_limits(&w, NO_EXPIRY, max), Ok(()));
}

#[test]
fn limited_recipients_must_be_on_the_allowlist_when_there_is_one() {
    let allowed = std::cell::RefCell::new(None);
    let w = Wallet::with_params(|e| {
        let to = Address::generate(e);
        let mut p = params(e, 5 * UNIT, 1_000, 2 * UNIT);
        p.recipients = vec![e, to.clone()];
        allowed.replace(Some(to));
        p
    });
    let allowed = allowed.take().unwrap();
    let stranger = Address::generate(&w.e);
    assert_eq!(
        try_set_limits(&w, NO_EXPIRY, vec![&w.e, limit(&stranger, UNIT)]),
        Err(MandateError::InvalidParams)
    );
    assert_eq!(
        try_set_limits(&w, NO_EXPIRY, vec![&w.e, limit(&allowed, UNIT)]),
        Ok(())
    );
    // off-allowlist recipients get nothing from remaining_for
    assert_eq!(
        w.policy_client()
            .remaining_for(&w.account, &w.pay_rule, &stranger),
        0
    );
}

#[test]
fn update_mandate_must_keep_room_for_the_recipient_limits() {
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let a = Address::generate(&w.e);
    owner_set_limits(&w, NO_EXPIRY, vec![&w.e, limit(&a, 4 * UNIT)]);
    w.e.mock_all_auths();
    let lower = w.policy_client().try_update_mandate(
        &w.account,
        &w.pay_rule,
        &(3 * UNIT),
        &UNIT,
        &Vec::new(&w.e),
        &hash(&w.e, 1),
    );
    assert_eq!(
        lower,
        Err(Ok(soroban_sdk::Error::from(MandateError::InvalidParams)))
    );
    let other = Address::generate(&w.e);
    let drops_recipient = w.policy_client().try_update_mandate(
        &w.account,
        &w.pay_rule,
        &(5 * UNIT),
        &UNIT,
        &vec![&w.e, other],
        &hash(&w.e, 1),
    );
    assert_eq!(
        drops_recipient,
        Err(Ok(soroban_sdk::Error::from(MandateError::InvalidParams)))
    );
    // an update that still fits keeps the expiry and limits
    w.policy_client().update_mandate(
        &w.account,
        &w.pay_rule,
        &(6 * UNIT),
        &UNIT,
        &Vec::new(&w.e),
        &hash(&w.e, 1),
    );
    w.e.set_auths(&[]);
    let m = w.policy_client().get_mandate(&w.account, &w.pay_rule);
    assert_eq!(m.recipient_limits.len(), 1);
}

#[test]
fn only_the_owner_can_set_limits() {
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let limits: Vec<RecipientLimit> = Vec::new(&w.e);
    let h = hash(&w.e, 9);
    let until = w.e.ledger().sequence() + 5;
    for rule in [w.pay_rule, OWNER_RULE] {
        let entry = w.signed_entry(&[&w.agent], &[rule], set_limits_inv(&w, until, &limits, &h));
        w.e.set_auths(&[entry]);
        assert!(w
            .policy_client()
            .try_set_limits(&w.account, &w.pay_rule, &until, &limits, &h)
            .is_err());
    }
    w.e.set_auths(&[]);
    let m = w.policy_client().get_mandate(&w.account, &w.pay_rule);
    assert_eq!(m.valid_until_ledger, NO_EXPIRY);
}

#[test]
fn set_limits_emits_one_event_and_payments_still_emit_none_from_the_policy() {
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let a = Address::generate(&w.e);
    owner_set_limits(
        &w,
        w.e.ledger().sequence() + 100,
        vec![&w.e, limit(&a, UNIT)],
    );
    assert_eq!(
        w.e.events()
            .all()
            .filter_by_contract(&w.policy)
            .events()
            .len(),
        1
    );
    assert!(w.agent_pay(&a, UNIT));
    assert!(w
        .e
        .events()
        .all()
        .filter_by_contract(&w.policy)
        .events()
        .is_empty());
}

#[test]
fn entry_size_stays_constant_across_payments_with_recipient_limits() {
    let w = Wallet::new(10 * UNIT, 800, 2 * UNIT);
    let a = Address::generate(&w.e);
    owner_set_limits(&w, NO_EXPIRY, vec![&w.e, limit(&a, 5 * UNIT)]);
    let size = || {
        let m = w.policy_client().get_mandate(&w.account, &w.pay_rule);
        (
            m.buckets.len(),
            m.recipient_limits.get(0).unwrap().buckets.len(),
        )
    };
    let before = size();
    for _ in 0..6 {
        assert!(w.agent_pay(&a, UNIT / 2));
        w.advance(150);
    }
    assert_eq!(size(), before);
    assert_eq!(before, (crate::budget::SLOTS, crate::budget::SLOTS));
}
