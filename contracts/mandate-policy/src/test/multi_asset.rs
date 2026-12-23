//! Budgets in more than one asset: one agent, one `:pay` rule per token, each with its
//! own mandate. Nothing in the contracts is USDC-specific; this pins that down.

extern crate std;

use soroban_sdk::{testutils::Address as _, token, vec, Address, IntoVal, Map, String, Val};

use super::helpers::{contract_fn, oz_account, oz_signer, params, to_scval, Wallet, UNIT};

/// A second token (think EURC next to USDC) with its own agent rule and mandate.
struct SecondAsset {
    token: Address,
    rule: u32,
}

fn add_second_asset(w: &Wallet, budget: i128, period: u32, max_per_tx: i128) -> SecondAsset {
    let e = &w.e;
    let token = e
        .register_stellar_asset_contract_v2(Address::generate(e))
        .address();
    e.mock_all_auths();
    token::StellarAssetClient::new(e, &token).mint(&w.account, &(1_000 * UNIT));
    let mut policies: Map<Address, Val> = Map::new(e);
    policies.set(
        w.policy.clone(),
        params(e, budget, period, max_per_tx).into_val(e),
    );
    let rule = w
        .account_client()
        .add_context_rule(
            &oz_account::ContextRuleType::CallContract(token.clone()),
            &String::from_str(e, "agt1:pay:eurc"),
            &None,
            &vec![e, oz_signer(e, &w.verifier, &w.agent)],
            &policies,
        )
        .id;
    e.set_auths(&[]);
    SecondAsset { token, rule }
}

/// The agent pays `amount` of `asset` under `rule_id`.
fn pay(w: &Wallet, asset: &Address, rule_id: u32, to: &Address, amount: i128) -> bool {
    let inv = contract_fn(
        asset,
        "transfer",
        std::vec![
            to_scval(&w.e, w.account.clone()),
            to_scval(&w.e, to.clone()),
            to_scval(&w.e, amount),
        ],
    );
    let entry = w.signed_entry(&[&w.agent], &[rule_id], inv);
    w.e.set_auths(&[entry]);
    let ok = token::Client::new(&w.e, asset)
        .try_transfer(&w.account, to, &amount)
        .is_ok();
    w.e.set_auths(&[]);
    ok
}

#[test]
fn each_asset_has_its_own_budget_and_cap() {
    // USDC: 5 per period, 2 per payment. EURC: 3 per period, 1 per payment.
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let eurc = add_second_asset(&w, 3 * UNIT, 1_000, UNIT);
    let to = Address::generate(&w.e);
    let m = w.policy_client().get_mandate(&w.account, &eurc.rule);
    assert_eq!((m.token.clone(), m.budget), (eurc.token.clone(), 3 * UNIT));

    // EURC's cap is its own: 2 EURC in one payment is refused, 1 is fine
    assert!(!pay(&w, &eurc.token, eurc.rule, &to, 2 * UNIT));
    for _ in 0..3 {
        assert!(pay(&w, &eurc.token, eurc.rule, &to, UNIT));
    }
    // EURC budget used up...
    assert!(!pay(&w, &eurc.token, eurc.rule, &to, UNIT));
    assert_eq!(
        w.policy_client().remaining_budget(&w.account, &eurc.rule),
        0
    );
    // ...and USDC is untouched
    assert_eq!(
        w.policy_client().remaining_budget(&w.account, &w.pay_rule),
        5 * UNIT
    );
    assert!(w.agent_pay(&to, 2 * UNIT));
    assert_eq!(token::Client::new(&w.e, &eurc.token).balance(&to), 3 * UNIT);
    assert_eq!(w.balance(&to), 2 * UNIT);
}

#[test]
fn a_rule_only_pays_its_own_asset() {
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let eurc = add_second_asset(&w, 3 * UNIT, 1_000, UNIT);
    let to = Address::generate(&w.e);
    // EURC transfer under the USDC rule, and USDC under the EURC rule: both refused
    assert!(!pay(&w, &eurc.token, w.pay_rule, &to, UNIT));
    assert!(!pay(&w, &w.token, eurc.rule, &to, UNIT));
    assert_eq!(w.balance(&to), 0);
    assert_eq!(token::Client::new(&w.e, &eurc.token).balance(&to), 0);
}

#[test]
fn pausing_one_asset_leaves_the_other_working() {
    let w = Wallet::new(5 * UNIT, 1_000, 2 * UNIT);
    let eurc = add_second_asset(&w, 3 * UNIT, 1_000, UNIT);
    let to = Address::generate(&w.e);
    w.e.mock_all_auths();
    w.policy_client().set_paused(&w.account, &eurc.rule, &true);
    w.e.set_auths(&[]);
    assert!(!pay(&w, &eurc.token, eurc.rule, &to, UNIT));
    assert!(w.agent_pay(&to, UNIT));
}

#[test]
fn assets_can_use_different_periods() {
    // USDC per day, EURC per week (in a small ledger scale)
    let w = Wallet::new(2 * UNIT, 800, 2 * UNIT);
    let eurc = add_second_asset(&w, UNIT, 8_000, UNIT);
    let to = Address::generate(&w.e);
    assert!(w.agent_pay(&to, 2 * UNIT));
    assert!(pay(&w, &eurc.token, eurc.rule, &to, UNIT));
    w.advance(900);
    // USDC window rolled over, EURC's hasn't
    assert!(w.agent_pay(&to, 2 * UNIT));
    assert!(!pay(&w, &eurc.token, eurc.rule, &to, UNIT));
}
