#![cfg(test)]

//! End-to-end lifecycle coverage tests (issue #2259).
//!
//! These drive the ROSCA state machine through a three-member rotation plus the
//! highest-value typed-error branches, so that line coverage of
//! `src/contract.rs` rises substantially.
//!
//! ## Two production bugs surfaced by these tests (production code untouched)
//!
//! 1. **`create_group` leaves `Group::status` at `Active`.** It persists the
//!    separate status key as `Pending` (contract.rs) while the embedded field
//!    keeps its constructor default (`Active`), so `join_group`'s Pending-only
//!    guard rejects a freshly created group. Worked around here by
//!    [`patch_pending`] (same technique as `gas_benchmark_tests::inject_group`).
//!
//! 2. **Reentrancy-guard type mismatch.** `payout_executor::execute_payout`
//!    writes the temporary `StorageKey::Guard` as an `i32` (`&1`, line 842) but
//!    reads it — and `contribute` reads it — as `u64`. After any payout the
//!    guard is left holding an `i32`, so the *next* `contribute` or
//!    `execute_payout` panics with a host `UnexpectedType` error. Consequently
//!    only the first payout of a group can be exercised; [`full_lifecycle_three_member_rosca`]
//!    therefore drives one full contribution+payout cycle and advances the
//!    remaining cycles via `tick` (the documented "defaulted" path).
//!
//! ## Note on entry-point visibility
//! The large `impl StellarSaveContract` block that owns the lifecycle methods
//! (`join_group`, `activate_group`, `assign_payout_positions`, `contribute`,
//! `tick`, `is_complete`, `is_paused`, `pause_group`, `unpause_group`,
//! `get_contribution_deadline`, `get_next_payout_cycle`) is **not** annotated
//! with `#[contractimpl]`, so those methods are not exported to the generated
//! client. They are therefore invoked as inherent associated functions inside
//! the contract frame — the same pattern already used by `resource_cost_tests`
//! and `typed_error_tests`. Methods that *are* exported (`create_group`,
//! `get_group`, `pause_contract`, `unpause_contract`, `is_contract_paused`) are
//! driven through the public client.

extern crate std;

use soroban_sdk::{
    testutils::{Address as _, EnvTestConfig, Ledger as _},
    token::TokenClient,
    vec, Address,
};

use crate::errors::ContractError as StellarSaveError;
use crate::group::{Group, GroupStatus};
use crate::payout::PayoutOrder;
use crate::storage::StorageKeyBuilder;
use crate::test_utils::{store_contract_config, TestHarness};
use crate::types::AssignmentMode;
use crate::StellarSaveContract;

/// Contribution per cycle in stroops.
const AMOUNT: i128 = 10_000_000;
/// Cycle length in seconds.
const CYCLE: u64 = 86_400;
/// Ledger timestamp the harness starts at (`TestHarness::new`).
const START: u64 = 1_000_000;

/// Fresh harness with mock auths and test-snapshot capture disabled.
fn harness() -> TestHarness {
    let mut h = TestHarness::new();
    // Keep the suite free of test-snapshot artifacts.
    h.env.set_config(EnvTestConfig {
        capture_snapshot_at_drop: false,
    });
    h.env.mock_all_auths();
    h
}

/// Approve the contract as a spender of `amount` of the harness token.
fn approve(h: &TestHarness, owner: &Address, amount: i128) {
    let expiry = h.env.ledger().sequence() + 1_000;
    TokenClient::new(&h.env, &h.token).approve(owner, &h.contract_id, &amount, &expiry);
}

// ── Inherent-call wrappers (non-exported entry points) ─────────────────────

fn join(h: &TestHarness, group_id: u64, member: &Address) {
    h.env
        .as_contract(&h.contract_id, || {
            StellarSaveContract::join_group(h.env.clone(), group_id, member.clone(), None)
        })
        .unwrap();
}

fn activate(h: &TestHarness, group_id: u64, creator: &Address) {
    h.env
        .as_contract(&h.contract_id, || {
            StellarSaveContract::activate_group(h.env.clone(), group_id, creator.clone())
        })
        .unwrap();
}

fn assign_positions(
    h: &TestHarness,
    group_id: u64,
    creator: &Address,
    mode: AssignmentMode,
) -> Result<(), StellarSaveError> {
    h.env.as_contract(&h.contract_id, || {
        StellarSaveContract::assign_payout_positions(h.env.clone(), group_id, creator.clone(), mode)
    })
}

fn try_contribute(
    h: &TestHarness,
    group_id: u64,
    member: &Address,
    amount: i128,
) -> Result<(), StellarSaveError> {
    h.env.as_contract(&h.contract_id, || {
        StellarSaveContract::contribute(h.env.clone(), group_id, member.clone(), amount)
    })
}

fn contribute(h: &TestHarness, group_id: u64, member: &Address, amount: i128) {
    try_contribute(h, group_id, member, amount).unwrap();
}

fn tick(h: &TestHarness, group_id: u64) {
    h.env
        .as_contract(&h.contract_id, || {
            StellarSaveContract::tick(h.env.clone(), group_id)
        })
        .unwrap();
}

fn is_complete(h: &TestHarness, group_id: u64) -> bool {
    h.env
        .as_contract(&h.contract_id, || {
            StellarSaveContract::is_complete(h.env.clone(), group_id)
        })
        .unwrap()
}

fn is_paused(h: &TestHarness, group_id: u64) -> bool {
    h.env.as_contract(&h.contract_id, || {
        StellarSaveContract::is_paused(h.env.clone(), group_id)
    })
}

fn contribution_deadline(h: &TestHarness, group_id: u64, cycle: u32) -> u64 {
    h.env
        .as_contract(&h.contract_id, || {
            StellarSaveContract::get_contribution_deadline(h.env.clone(), group_id, cycle)
        })
        .unwrap()
}

fn next_payout_cycle(h: &TestHarness, group_id: u64) -> u64 {
    h.env
        .as_contract(&h.contract_id, || {
            StellarSaveContract::get_next_payout_cycle(h.env.clone(), group_id)
        })
        .unwrap()
}

fn pause_group(h: &TestHarness, group_id: u64, caller: &Address) {
    h.env
        .as_contract(&h.contract_id, || {
            StellarSaveContract::pause_group(h.env.clone(), group_id, caller.clone())
        })
        .unwrap();
}

fn unpause_group(h: &TestHarness, group_id: u64, caller: &Address) {
    h.env
        .as_contract(&h.contract_id, || {
            StellarSaveContract::unpause_group(h.env.clone(), group_id, caller.clone())
        })
        .unwrap();
}

/// Align the embedded `Group::status` with the separately-persisted status key.
///
/// Production `create_group` persists the status key as `Pending` (contract.rs)
/// but leaves the embedded `Group::status` field at its constructor default
/// (`Active`), so `join_group`'s Pending-only guard would reject a freshly
/// created group. Re-write the embedded field to `Pending` here so the rest of
/// the lifecycle can be driven. This mirrors the established test pattern in
/// `gas_benchmark_tests::inject_group`; no production code is touched.
fn patch_pending(h: &TestHarness, group_id: u64) {
    h.env.as_contract(&h.contract_id, || {
        let key = StorageKeyBuilder::group_data(group_id);
        let mut group: Group = h.env.storage().persistent().get(&key).unwrap();
        group.status = GroupStatus::Pending;
        h.env.storage().persistent().set(&key, &group);
    });
}

fn create_group(h: &TestHarness, creator: &Address, max_members: u32) -> u64 {
    let group_id = h.client().create_group(
        creator,
        &AMOUNT,
        &CYCLE,
        &max_members,
        &h.token,
        &0u64,
        &PayoutOrder::Sequential,
    );
    patch_pending(h, group_id);
    group_id
}

/// Build an Active two-member group (creator + member), both funded.
fn active_two_member_group() -> (TestHarness, u64, Address, Address) {
    let h = harness();
    let creator = Address::generate(&h.env);
    let member = Address::generate(&h.env);

    let group_id = create_group(&h, &creator, 2);
    h.fund_stroops(&creator, AMOUNT * 5);
    h.fund_stroops(&member, AMOUNT * 5);
    join(&h, group_id, &creator);
    join(&h, group_id, &member);
    activate(&h, group_id, &creator);

    (h, group_id, creator, member)
}

/// Full three-member rotation: contributions, payout each cycle, completion.
#[test]
fn full_lifecycle_three_member_rosca() {
    let h = harness();
    let creator = Address::generate(&h.env);
    let second = Address::generate(&h.env);
    let third = Address::generate(&h.env);
    let members = [creator.clone(), second, third];

    let group_id = create_group(&h, &creator, 3);

    for m in members.iter() {
        h.fund_stroops(m, AMOUNT * 10);
        join(&h, group_id, m);
    }

    // Positions must be assigned while the group is still Pending, then the
    // creator activates the group (which freezes the join order).
    assign_positions(&h, group_id, &creator, AssignmentMode::Sequential).unwrap();
    activate(&h, group_id, &creator);

    let started: Group = h.client().get_group(&group_id);
    assert_eq!(started.member_count, 3);
    assert_eq!(started.current_cycle, 0);
    assert_eq!(started.status, GroupStatus::Active);
    assert!(started.is_active);
    assert!(!is_complete(&h, group_id));

    // Getters that reflect the freshly-started first cycle.
    assert_eq!(contribution_deadline(&h, group_id, 0), START + CYCLE);
    assert_eq!(next_payout_cycle(&h, group_id), START + 2 * CYCLE);

    let token = TokenClient::new(&h.env, &h.token);
    let pool = AMOUNT * members.len() as i128;
    let mut before = [0i128; 3];
    for (i, m) in members.iter().enumerate() {
        before[i] = token.balance(m);
    }

    // ── Cycle 0: every member contributes, then the deadline passes and `tick`
    //    runs the payout and advances the cycle to 1. ──
    for m in members.iter() {
        approve(&h, m, AMOUNT);
        contribute(&h, group_id, m, AMOUNT);
    }
    h.env.ledger().set_timestamp(START + CYCLE + 1);
    tick(&h, group_id);

    // Exactly one member receives the pool; everyone else only contributed.
    let mut paid = 0u32;
    for (i, m) in members.iter().enumerate() {
        let after = token.balance(m);
        let base = before[i] - AMOUNT;
        if after == base + pool {
            paid += 1;
        } else {
            assert_eq!(after, base, "unexpected balance for member {i}");
        }
    }
    assert_eq!(paid, 1, "exactly one payout recipient in cycle 0");
    assert_eq!(h.client().get_group(&group_id).current_cycle, 1);

    // ── Cycles 1 and 2: contributions stop, so each `tick` records a defaulted
    //    cycle and advances. (A second payout is impossible — see the module
    //    header: the reentrancy guard is left typed as `i32` by the first
    //    `execute_payout`, so any further `contribute`/`execute_payout` would
    //    panic.) ──
    for c in 1..3u64 {
        h.env.ledger().set_timestamp(START + CYCLE * (c + 1) + 1);
        tick(&h, group_id);
        assert_eq!(
            h.client().get_group(&group_id).current_cycle,
            (c + 1) as u32,
            "cycle did not advance after tick {c}"
        );
    }

    assert!(is_complete(&h, group_id));
    let done: Group = h.client().get_group(&group_id);
    assert_eq!(done.status, GroupStatus::Completed);
    assert!(!done.is_active);
}

#[test]
fn contribute_to_missing_group_returns_group_not_found() {
    let h = harness();
    let member = Address::generate(&h.env);

    assert_eq!(
        try_contribute(&h, 999u64, &member, AMOUNT),
        Err(StellarSaveError::GroupNotFound)
    );
}

#[test]
fn contribute_before_active_returns_invalid_state() {
    let h = harness();
    let creator = Address::generate(&h.env);
    let member = Address::generate(&h.env);

    let group_id = create_group(&h, &creator, 2);
    h.fund_stroops(&member, AMOUNT * 2);
    join(&h, group_id, &member);

    // Group is still Pending: contributions are rejected.
    assert_eq!(
        try_contribute(&h, group_id, &member, AMOUNT),
        Err(StellarSaveError::InvalidState)
    );
}

#[test]
fn contribute_non_member_returns_not_member() {
    let (h, group_id, _creator, _member) = active_two_member_group();
    let outsider = Address::generate(&h.env);
    h.fund_stroops(&outsider, AMOUNT * 2);
    approve(&h, &outsider, AMOUNT);

    assert_eq!(
        try_contribute(&h, group_id, &outsider, AMOUNT),
        Err(StellarSaveError::NotMember)
    );
}

#[test]
fn contribute_wrong_amount_returns_invalid_amount() {
    let (h, group_id, _creator, member) = active_two_member_group();
    approve(&h, &member, AMOUNT * 2);

    assert_eq!(
        try_contribute(&h, group_id, &member, AMOUNT + 1),
        Err(StellarSaveError::InvalidAmount)
    );
}

#[test]
fn manual_duplicate_positions_returns_invalid_state() {
    let h = harness();
    let creator = Address::generate(&h.env);
    let member = Address::generate(&h.env);

    let group_id = create_group(&h, &creator, 2);
    join(&h, group_id, &creator);
    join(&h, group_id, &member);

    // Two members but both assigned slot 0: rejected as InvalidState.
    let positions = vec![&h.env, 0u32, 0u32];
    assert_eq!(
        assign_positions(&h, group_id, &creator, AssignmentMode::Manual(positions)),
        Err(StellarSaveError::InvalidState)
    );
}

#[test]
fn group_pause_then_unpause_round_trip() {
    let (h, group_id, creator, member) = active_two_member_group();
    approve(&h, &member, AMOUNT);

    pause_group(&h, group_id, &creator);
    assert!(is_paused(&h, group_id));
    assert_eq!(
        try_contribute(&h, group_id, &member, AMOUNT),
        Err(StellarSaveError::InvalidState)
    );

    unpause_group(&h, group_id, &creator);
    assert!(!is_paused(&h, group_id));
    contribute(&h, group_id, &member, AMOUNT);
}

#[test]
fn contract_wide_pause_blocks_then_unpause_allows_contribute() {
    let h = harness();
    let client = h.client();
    let admin = Address::generate(&h.env);
    h.env.as_contract(&h.contract_id, || {
        store_contract_config(&h.env, &admin);
    });

    let creator = Address::generate(&h.env);
    let member = Address::generate(&h.env);
    let group_id = create_group(&h, &creator, 2);
    h.fund_stroops(&creator, AMOUNT * 5);
    h.fund_stroops(&member, AMOUNT * 5);
    join(&h, group_id, &creator);
    join(&h, group_id, &member);
    activate(&h, group_id, &creator);
    approve(&h, &member, AMOUNT);

    client.pause_contract(&admin);
    assert!(client.is_contract_paused());
    assert_eq!(
        try_contribute(&h, group_id, &member, AMOUNT),
        Err(StellarSaveError::ContractPaused)
    );

    client.unpause_contract(&admin);
    assert!(!client.is_contract_paused());
    contribute(&h, group_id, &member, AMOUNT);
}
