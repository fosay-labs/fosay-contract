//! Contract entry points (SPEC §4 "Functions").

use soroban_sdk::{
    auth::Context, contract, contractimpl, panic_with_error, Address, BytesN, Env, Vec,
};
use stellar_accounts::{
    policies::Policy,
    smart_account::{ContextRule, Signer},
};

use crate::{
    budget,
    errors::MandateError,
    events, storage,
    types::{MandateData, MandateParams, RecipientLimit, NO_EXPIRY},
    validation,
};

/// The FOSAY mandate policy contract. One deployment serves every FOSAY wallet;
/// state is keyed by `(smart_account, context_rule_id)`.
#[contract]
pub struct MandatePolicy;

#[contractimpl]
impl Policy for MandatePolicy {
    type AccountParams = MandateParams;

    /// Enforces the mandate for one authorized call (SPEC §4 `enforce`).
    ///
    /// Auth: `smart_account` (the account calls this from `__check_auth`).
    /// Checks, in order: installed, not paused, not expired, all rule signers
    /// authenticated (I3), call is a positive `transfer` of the mandate's token, per-tx
    /// cap, recipient allowlist, the recipient's own rolling budget (if it has one), the
    /// mandate's rolling budget. Records the spend.
    ///
    /// Emits **no events** (I7) and does **not** extend TTL (SPIKES S4).
    ///
    /// Errors: `NotInstalled`, `Paused`, `MandateExpired`, `SignerMissing`, `NotAllowed`,
    /// `PerTxLimitExceeded`, `RecipientNotAllowed`, `RecipientLimitExceeded`,
    /// `BudgetExceeded`, `MathOverflow`.
    fn enforce(
        e: &Env,
        context: Context,
        authenticated_signers: Vec<Signer>,
        context_rule: ContextRule,
        smart_account: Address,
    ) {
        smart_account.require_auth();
        let mut data = storage::load_or_panic(e, &smart_account, context_rule.id);
        if data.paused {
            panic_with_error!(e, MandateError::Paused)
        }
        if is_expired(e, &data) {
            panic_with_error!(e, MandateError::MandateExpired)
        }
        validation::require_all_signers(e, &context_rule, &authenticated_signers);
        let transfer = validation::decode_transfer(e, &context, &data.token);
        if transfer.amount > data.max_per_tx {
            panic_with_error!(e, MandateError::PerTxLimitExceeded)
        }
        if !data.recipients.is_empty() && !data.recipients.contains(&transfer.to) {
            panic_with_error!(e, MandateError::RecipientNotAllowed)
        }
        let idx = budget::current_index(e.ledger().sequence(), data.period_ledgers);
        if let Some(pos) = data
            .recipient_limits
            .iter()
            .position(|l| l.to == transfer.to)
        {
            let pos = pos as u32;
            let mut limit = data
                .recipient_limits
                .get(pos)
                .unwrap_or_else(|| panic_with_error!(e, MandateError::MathOverflow));
            let after = budget::spent(&limit.buckets, idx)
                .and_then(|s| s.checked_add(transfer.amount))
                .unwrap_or_else(|| panic_with_error!(e, MandateError::MathOverflow));
            if after > limit.budget {
                panic_with_error!(e, MandateError::RecipientLimitExceeded)
            }
            limit.buckets = budget::record(&limit.buckets, idx, transfer.amount)
                .unwrap_or_else(|| panic_with_error!(e, MandateError::MathOverflow));
            data.recipient_limits.set(pos, limit);
        }
        let after = budget::spent(&data.buckets, idx)
            .and_then(|s| s.checked_add(transfer.amount))
            .unwrap_or_else(|| panic_with_error!(e, MandateError::MathOverflow));
        if after > data.budget {
            panic_with_error!(e, MandateError::BudgetExceeded)
        }
        data.buckets = budget::record(&data.buckets, idx, transfer.amount)
            .unwrap_or_else(|| panic_with_error!(e, MandateError::MathOverflow));
        storage::save(e, &smart_account, context_rule.id, &data);
    }

    /// Installs a mandate on a `CallContract(token)` rule (SPEC §4 `install`).
    ///
    /// Auth: `smart_account` (called by the account from `add_context_rule` / `add_policy`).
    /// Errors: `OnlyCallContractAllowed`, `AlreadyInstalled`, `InvalidParams`.
    /// Events: `MandateInstalled`.
    fn install(
        e: &Env,
        install_params: MandateParams,
        context_rule: ContextRule,
        smart_account: Address,
    ) {
        smart_account.require_auth();
        let token = validation::rule_token(e, &context_rule);
        if storage::has(e, &smart_account, context_rule.id) {
            panic_with_error!(e, MandateError::AlreadyInstalled)
        }
        validation::validate_limits(
            e,
            install_params.budget,
            install_params.max_per_tx,
            &install_params.recipients,
        );
        validation::validate_period(e, install_params.period_ledgers);
        let data = MandateData {
            token,
            budget: install_params.budget,
            period_ledgers: install_params.period_ledgers,
            max_per_tx: install_params.max_per_tx,
            recipients: install_params.recipients,
            mandate_hash: install_params.mandate_hash,
            paused: false,
            buckets: budget::empty_ring(e),
            valid_until_ledger: NO_EXPIRY,
            recipient_limits: Vec::new(e),
        };
        storage::save_and_extend(e, &smart_account, context_rule.id, &data);
        events::emit_installed(e, &smart_account, context_rule.id, &data);
    }

    /// Removes the mandate (SPEC §4 `uninstall`); called when the rule or policy is
    /// removed, i.e. the agent is revoked. No error if nothing is installed.
    ///
    /// Auth: `smart_account`. Events: `MandateUninstalled`.
    fn uninstall(e: &Env, context_rule: ContextRule, smart_account: Address) {
        smart_account.require_auth();
        storage::remove(e, &smart_account, context_rule.id);
        events::emit_uninstalled(e, &smart_account, context_rule.id);
    }
}

#[contractimpl]
impl MandatePolicy {
    /// Pauses or unpauses the mandate (SPEC §4 `set_paused`): freeze / unfreeze the agent.
    ///
    /// Auth: `smart_account`. Agent rules never cover this contract (I1), so in practice
    /// only the owner rule can authorize it.
    /// Errors: `NotInstalled`. Events: `MandatePaused`.
    pub fn set_paused(e: &Env, smart_account: Address, context_rule_id: u32, paused: bool) {
        smart_account.require_auth();
        let mut data = storage::load_or_panic(e, &smart_account, context_rule_id);
        data.paused = paused;
        storage::save_and_extend(e, &smart_account, context_rule_id, &data);
        events::emit_paused(e, &smart_account, context_rule_id, paused);
    }

    /// Changes budget, per-tx cap, allowlist and mandate hash (SPEC §4 `update_mandate`).
    ///
    /// Keeps `token`, `period_ledgers`, `paused`, the expiry, the recipient limits and
    /// the spend already recorded in the current window. The new budget and allowlist
    /// must still fit the recipient limits (change those first with `set_limits`).
    /// Auth: `smart_account`. Errors: `NotInstalled`, `InvalidParams`.
    /// Events: `MandateUpdated`.
    pub fn update_mandate(
        e: &Env,
        smart_account: Address,
        context_rule_id: u32,
        budget: i128,
        max_per_tx: i128,
        recipients: Vec<Address>,
        mandate_hash: BytesN<32>,
    ) {
        smart_account.require_auth();
        let mut data = storage::load_or_panic(e, &smart_account, context_rule_id);
        validation::validate_limits(e, budget, max_per_tx, &recipients);
        validation::validate_recipient_limits(
            e,
            &validation::limits_of(e, &data.recipient_limits),
            budget,
            &recipients,
        );
        data.budget = budget;
        data.max_per_tx = max_per_tx;
        data.recipients = recipients;
        data.mandate_hash = mandate_hash;
        storage::save_and_extend(e, &smart_account, context_rule_id, &data);
        events::emit_updated(e, &smart_account, context_rule_id, &data);
    }

    /// Sets the mandate's expiry and per-recipient budgets (SPEC §4 `set_limits`).
    ///
    /// `valid_until_ledger` is the last ledger on which the agent may pay; 0 removes the
    /// expiry. After it, `enforce` fails with `MandateExpired` and the agent can only ask
    /// for approval. Each `RecipientLimit` gives one recipient its own rolling budget over
    /// the mandate's period, on top of the mandate budget; the full list replaces the
    /// current one, and spend already recorded for a recipient that stays is kept.
    /// `mandate_hash` is the hash of the mandate document that now includes these limits.
    ///
    /// Auth: `smart_account` (the owner rule, as for `update_mandate`).
    /// Errors: `NotInstalled`, `InvalidParams`. Events: `MandateLimitsSet`.
    pub fn set_limits(
        e: &Env,
        smart_account: Address,
        context_rule_id: u32,
        valid_until_ledger: u32,
        recipient_limits: Vec<RecipientLimit>,
        mandate_hash: BytesN<32>,
    ) {
        smart_account.require_auth();
        let mut data = storage::load_or_panic(e, &smart_account, context_rule_id);
        validation::validate_expiry(e, valid_until_ledger);
        validation::validate_recipient_limits(e, &recipient_limits, data.budget, &data.recipients);
        data.valid_until_ledger = valid_until_ledger;
        data.recipient_limits = budget::merge_limits(e, &data.recipient_limits, &recipient_limits);
        data.mandate_hash = mandate_hash;
        storage::save_and_extend(e, &smart_account, context_rule_id, &data);
        events::emit_limits_set(e, &smart_account, context_rule_id, &data, recipient_limits);
    }

    /// Extends the TTL of a mandate entry (SPEC §4 `extend_ttl`). No auth: anyone (the
    /// FOSAY keeper) may pay to keep a wallet's payments in the cheap steady state.
    /// Errors: `NotInstalled`.
    pub fn extend_ttl(e: &Env, smart_account: Address, context_rule_id: u32) {
        if !storage::has(e, &smart_account, context_rule_id) {
            panic_with_error!(e, MandateError::NotInstalled)
        }
        storage::extend(e, &smart_account, context_rule_id);
    }

    /// Returns the stored mandate (SPEC §4 `get_mandate`). Errors: `NotInstalled`.
    pub fn get_mandate(e: &Env, smart_account: Address, context_rule_id: u32) -> MandateData {
        storage::load_or_panic(e, &smart_account, context_rule_id)
    }

    /// Budget left in the current rolling window, or 0 while paused or expired
    /// (SPEC §4 `remaining_budget`). The agent calls this to choose between paying and
    /// proposing an approval request. Errors: `NotInstalled`, `MathOverflow`.
    pub fn remaining_budget(e: &Env, smart_account: Address, context_rule_id: u32) -> i128 {
        let data = storage::load_or_panic(e, &smart_account, context_rule_id);
        if data.paused || is_expired(e, &data) {
            return 0;
        }
        let idx = budget::current_index(e.ledger().sequence(), data.period_ledgers);
        left(e, &data.buckets, idx, data.budget)
    }

    /// What the agent can still pay `to` right now (SPEC §4 `remaining_for`): the
    /// mandate's remaining budget, capped by `to`'s own remaining budget if it has one;
    /// 0 while paused, expired, or if `to` is not on a non-empty allowlist. It does not
    /// apply `max_per_tx`. Errors: `NotInstalled`, `MathOverflow`.
    pub fn remaining_for(
        e: &Env,
        smart_account: Address,
        context_rule_id: u32,
        to: Address,
    ) -> i128 {
        let data = storage::load_or_panic(e, &smart_account, context_rule_id);
        if data.paused
            || is_expired(e, &data)
            || (!data.recipients.is_empty() && !data.recipients.contains(&to))
        {
            return 0;
        }
        let idx = budget::current_index(e.ledger().sequence(), data.period_ledgers);
        let overall = left(e, &data.buckets, idx, data.budget);
        match data.recipient_limits.iter().find(|l| l.to == to) {
            Some(l) => overall.min(left(e, &l.buckets, idx, l.budget)),
            None => overall,
        }
    }
}

/// Whether the mandate's expiry ledger has passed.
fn is_expired(e: &Env, data: &MandateData) -> bool {
    data.valid_until_ledger != NO_EXPIRY && e.ledger().sequence() > data.valid_until_ledger
}

/// `budget` minus what the ring recorded in the live window ending at `idx`, at least 0.
fn left(e: &Env, ring: &Vec<crate::types::Bucket>, idx: u32, budget: i128) -> i128 {
    let spent = budget::spent(ring, idx)
        .unwrap_or_else(|| panic_with_error!(e, MandateError::MathOverflow));
    budget.saturating_sub(spent).max(0)
}
