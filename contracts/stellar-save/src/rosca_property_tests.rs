//! Property-based tests for ROSCA invariants (issue #2258).
//!
//! A ROSCA (rotational savings and credit association) must satisfy two
//! fundamental invariants, exercised here over randomly generated group
//! scenarios (2–20 members, arbitrary contribution amounts, arbitrary seeds):
//!
//! 1. **Balances are conserved** — over a complete rotation the total amount
//!    contributed equals the total amount paid out. The pool maths and the
//!    zero-fee payout path (v1) create and destroy no value.
//! 2. **Payout order is fair** — the assigned payout order is a bijection of
//!    the member set onto the payout slots: every slot `0..n` is used exactly
//!    once, so across a full rotation each member receives the pot exactly once
//!    and no member is starved or double-paid.
//!
//! The suite drives the real production code (`PoolCalculator` and
//! `StellarSaveContract::randomize_payout_order`) rather than a re-implementation,
//! so a regression in either invariant fails the tests.
#[cfg(test)]
mod rosca_property_tests {
    extern crate std;

    use proptest::prelude::*;
    use soroban_sdk::testutils::{Address as _, EnvTestConfig};
    use soroban_sdk::{Address, Env, Map, Vec};

    use crate::contract::StellarSaveContract;
    use crate::group::Group;
    use crate::pool::PoolCalculator;
    use crate::storage::StorageKeyBuilder;
    use crate::validation::validate_unique_positions;

    // ── Strategies ────────────────────────────────────────────────────────────

    /// Valid group size (2–20 members, matching protocol limits).
    fn valid_member_count() -> impl Strategy<Value = u32> {
        2_u32..=20_u32
    }

    /// Positive per-member contribution in stroops (1 stroop .. 1 000 000 XLM).
    fn positive_amount() -> impl Strategy<Value = i128> {
        1_i128..=1_000_000_000_000_i128
    }

    /// Arbitrary group identifier.
    fn any_group_id() -> impl Strategy<Value = u64> {
        1_u64..=u64::MAX
    }

    /// Environment for a property case with snapshot capture disabled.
    ///
    /// Proptest runs hundreds of cases; without this each case would emit a
    /// `test_snapshots/*.json` artifact.
    fn property_env() -> Env {
        let mut env = Env::default();
        env.mock_all_auths();
        env.set_config(EnvTestConfig {
            capture_snapshot_at_drop: false,
        });
        env
    }

    /// Seed a group record plus its member map into contract storage.
    ///
    /// Returns the ordered member list so callers can reason about which
    /// address should occupy each payout slot.
    fn seed_group(env: &Env, group_id: u64, n: u32) -> Vec<Address> {
        let creator = Address::generate(env);
        let group = Group::new(
            env,
            group_id,
            creator,
            10_000_000,
            604_800,
            n,
            2,
            1_000_000,
            0,
        );
        env.storage()
            .persistent()
            .set(&StorageKeyBuilder::group_data(group_id), &group);

        let mut members = Vec::new(env);
        let mut members_map: Map<u32, Address> = Map::new(env);
        for i in 0..n {
            let member = Address::generate(env);
            members_map.set(i, member.clone());
            members.push_back(member);
        }
        env.storage()
            .persistent()
            .set(&StorageKeyBuilder::group_members(group_id), &members_map);

        members
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 256,
            .. ProptestConfig::default()
        })]

        /// Invariant 1 — balances conserved across a full rotation.
        ///
        /// A rotation has `n` cycles; each cycle collects `contribution × n`
        /// and pays the whole pool to exactly one member. Total in equals total
        /// out, and (v1, zero fees) no value is skimmed off the payout.
        #[test]
        fn prop_full_rotation_conserves_balances(
            amount in positive_amount(),
            n in valid_member_count(),
        ) {
            // Pool collected in a single cycle.
            let pool = PoolCalculator::calculate_total_pool(amount, n).unwrap();
            prop_assert_eq!(pool, amount * i128::from(n));

            // A ROSCA pays out the whole pool each cycle; v1 charges no fee.
            let payout = PoolCalculator::calculate_payout_amount(pool).unwrap();
            prop_assert_eq!(payout, pool, "v1 payout must equal the full pool");

            // Over n cycles: n pools in, n pools out.
            let total_contributed = pool.checked_mul(i128::from(n)).unwrap();
            let total_distributed = payout.checked_mul(i128::from(n)).unwrap();
            prop_assert_eq!(
                total_contributed,
                total_distributed,
                "value leaked during rotation: in={} out={}",
                total_contributed,
                total_distributed
            );
        }

        /// Invariant 1 (per-cycle) — a partial cycle can never collect more than
        /// the full pool, so contributors are never over-credited.
        #[test]
        fn prop_partial_cycle_pool_never_exceeds_full_pool(
            amount in positive_amount(),
            n in valid_member_count(),
            contributed in 0_u32..=20_u32,
        ) {
            let contributed = contributed.min(n);
            let full_pool = PoolCalculator::calculate_total_pool(amount, n).unwrap();
            let partial = amount.checked_mul(i128::from(contributed)).unwrap();
            prop_assert!(
                partial <= full_pool,
                "partial pool {} exceeded full pool {}",
                partial,
                full_pool
            );
        }

        /// Invariant 2 — the payout order is a permutation (fairness).
        ///
        /// `randomize_payout_order` must return a bijection of the member set
        /// onto the payout slots `0..n`: every slot appears exactly once.
        #[test]
        fn prop_randomized_payout_order_is_a_permutation(
            n in valid_member_count(),
            group_id in any_group_id(),
            seed in any::<u64>(),
        ) {
            let env = property_env();
            let contract_id = env.register(StellarSaveContract, ());

            let (positions, members, sequence) = env.as_contract(&contract_id, || {
                let members = seed_group(&env, group_id, n);
                let positions =
                    StellarSaveContract::randomize_payout_order(env.clone(), group_id, seed);
                let sequence = env
                    .storage()
                    .persistent()
                    .get::<_, Vec<Address>>(&StorageKeyBuilder::payout_sequence(group_id));
                (positions, members, sequence)
            });

            let positions = positions.expect("randomize_payout_order must succeed");
            let sequence = sequence.expect("payout sequence must be stored");

            prop_assert_eq!(positions.len(), n);
            prop_assert_eq!(sequence.len(), n);

            // Every slot in 0..n is assigned exactly once (no gaps, no repeats).
            let mut seen = std::vec![false; n as usize];
            for i in 0..positions.len() {
                let slot = positions.get(i).unwrap() as usize;
                prop_assert!(slot < n as usize, "slot {} out of range", slot);
                prop_assert!(!seen[slot], "payout slot {} assigned more than once", slot);
                seen[slot] = true;
            }
            prop_assert!(
                seen.iter().all(|&assigned| assigned),
                "some payout slot was never assigned"
            );

            // The stored sequence is a permutation of the seeded member set.
            let mut matched = std::vec![false; n as usize];
            for i in 0..sequence.len() {
                let address = sequence.get(i).unwrap();
                let mut found = false;
                for j in 0..members.len() {
                    if members.get(j).unwrap() == address {
                        matched[j as usize] = true;
                        found = true;
                    }
                }
                prop_assert!(found, "stored sequence contains an unknown address");
            }
            prop_assert!(
                matched.iter().all(|&m| m),
                "some member was dropped from the payout sequence"
            );
        }

        /// Fairness at the record level: an assignment is accepted iff it is
        /// duplicate-free, matching `assign_payout_positions`'s manual-mode check.
        #[test]
        fn prop_duplicate_payout_slots_are_rejected(
            n in valid_member_count(),
            raw_index in 1_u32..=100_u32,
        ) {
            let env = Env::default();

            let mut distinct = Vec::new(&env);
            for i in 0..n {
                distinct.push_back(i);
            }
            prop_assert!(validate_unique_positions(&distinct).is_ok());

            // Overwrite an in-range slot (never index 0) with slot 0's value so
            // the vector is guaranteed to contain a genuine duplicate.
            let dup_index = (raw_index % (n - 1)) + 1;
            let mut with_dup = distinct.clone();
            with_dup.set(dup_index, distinct.get(0).unwrap());
            prop_assert!(
                validate_unique_positions(&with_dup).is_err(),
                "duplicate payout slots must be rejected"
            );
        }
    }
}
