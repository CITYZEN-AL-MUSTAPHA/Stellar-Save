//! Tests for the typed-error paths introduced by the `unwrap`/`panic!` →
//! `Result` refactor (issue #2260).
//!
//! The refactor replaced reachable panicking index accesses in the payout-order
//! and validation code with graceful `StellarSaveError` values. These tests
//! assert that the affected entry points now *return* a typed error instead of
//! aborting the contract, and that the happy path is unaffected.
#[cfg(test)]
mod typed_error_tests {
    extern crate std;

    use soroban_sdk::testutils::{Address as _, EnvTestConfig};
    use soroban_sdk::{Address, Env, Map, Vec};

    use crate::contract::StellarSaveContract;
    use crate::errors::ContractError as StellarSaveError;
    use crate::group::Group;
    use crate::storage::StorageKeyBuilder;
    use crate::types::AssignmentMode;
    use crate::validation::validate_unique_positions;

    /// Fresh mock-auth environment with snapshot capture disabled.
    fn test_env() -> Env {
        let mut env = Env::default();
        env.mock_all_auths();
        env.set_config(EnvTestConfig {
            capture_snapshot_at_drop: false,
        });
        env
    }

    /// Seed a group owned by `creator` together with `n` members.
    fn seed_group(env: &Env, group_id: u64, creator: &Address, n: u32) -> Vec<Address> {
        let group = Group::new(
            env,
            group_id,
            creator.clone(),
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

    #[test]
    fn randomize_payout_order_rejects_second_call_with_invalid_state() {
        let env = test_env();
        let contract_id = env.register(StellarSaveContract, ());
        let group_id = 7_u64;
        let creator = Address::generate(&env);

        let (first, second) = env.as_contract(&contract_id, || {
            let _ = seed_group(&env, group_id, &creator, 3);
            let first = StellarSaveContract::randomize_payout_order(env.clone(), group_id, 1);
            // The one-time sequence store makes a second shuffle illegal.
            let second = StellarSaveContract::randomize_payout_order(env.clone(), group_id, 2);
            (first, second)
        });

        assert!(first.is_ok(), "first randomization should succeed");
        assert!(
            matches!(second, Err(StellarSaveError::InvalidState)),
            "second randomization must be rejected, got {:?}",
            second
        );
    }

    #[test]
    fn randomize_payout_order_missing_group_returns_group_not_found() {
        let env = test_env();
        let contract_id = env.register(StellarSaveContract, ());

        let result = env.as_contract(&contract_id, || {
            StellarSaveContract::randomize_payout_order(env.clone(), 999_u64, 1)
        });

        assert!(
            matches!(result, Err(StellarSaveError::GroupNotFound)),
            "missing group must surface GroupNotFound, got {:?}",
            result
        );
    }

    #[test]
    fn assign_payout_positions_manual_duplicate_positions_rejected() {
        let env = test_env();
        let contract_id = env.register(StellarSaveContract, ());
        let group_id = 42_u64;
        let creator = Address::generate(&env);

        let result = env.as_contract(&contract_id, || {
            let _ = seed_group(&env, group_id, &creator, 2);
            let mut positions = Vec::new(&env);
            positions.push_back(0_u32);
            positions.push_back(0_u32); // duplicate slot

            StellarSaveContract::assign_payout_positions(
                env.clone(),
                group_id,
                creator.clone(),
                AssignmentMode::Manual(positions),
            )
        });

        assert!(
            matches!(result, Err(StellarSaveError::InvalidState)),
            "duplicate manual positions must be rejected, got {:?}",
            result
        );
    }

    #[test]
    fn assign_payout_positions_manual_length_mismatch_rejected() {
        let env = test_env();
        let contract_id = env.register(StellarSaveContract, ());
        let group_id = 43_u64;
        let creator = Address::generate(&env);

        let result = env.as_contract(&contract_id, || {
            let _ = seed_group(&env, group_id, &creator, 3);
            let mut positions = Vec::new(&env);
            positions.push_back(0_u32); // only one slot for three members

            StellarSaveContract::assign_payout_positions(
                env.clone(),
                group_id,
                creator.clone(),
                AssignmentMode::Manual(positions),
            )
        });

        assert!(
            matches!(result, Err(StellarSaveError::InvalidState)),
            "wrong-length manual positions must be rejected, got {:?}",
            result
        );
    }

    #[test]
    fn validate_unique_positions_accepts_permutation_and_rejects_duplicate() {
        let env = Env::default();

        let mut ok = Vec::new(&env);
        ok.push_back(0_u32);
        ok.push_back(1_u32);
        ok.push_back(2_u32);
        assert!(validate_unique_positions(&ok).is_ok());

        let mut dup = Vec::new(&env);
        dup.push_back(1_u32);
        dup.push_back(1_u32);
        assert!(matches!(
            validate_unique_positions(&dup),
            Err(StellarSaveError::InvalidState)
        ));
    }
}
