//! The `SequencerRegistry` system contract for the `MegaETH` EVM.
//!
//! Tracks two independent roles: system address (Oracle/system-tx authority) and
//! sequencer (mini-block signing). Each role has its own change lifecycle.
//!
//! Unlike intercepted system contracts (`LimitControl`, `AccessControl`), this contract runs
//! normal on-chain bytecode. It does not have an interceptor.
//!
//! Deployed via raw state patch with initial storage seeded at deploy time.
//! Due changes are applied via a single pre-block EVM system call to
//! `applyPendingChanges()`, following the same pattern as EIP-2935 and EIP-4788.
//! The current system transaction sender should always be read through
//! [`resolve_system_address`], which returns the legacy constant for pre-REX5 and
//! reads the on-chain `SequencerRegistry` state for REX5+.

use alloy_evm::Database;
use alloy_primitives::{address, Address, Bytes, U256};
use alloy_sol_types::SolCall;
use mega_system_contracts::sequencer_registry::storage_slots::{
    ADMIN, CURRENT_SEQUENCER, CURRENT_SYSTEM_ADDRESS, INITIAL_FROM_BLOCK, INITIAL_SEQUENCER,
    INITIAL_SYSTEM_ADDRESS, MIN_ROTATION_DELAY, PENDING_SEQUENCER, PENDING_SYSTEM_ADDRESS,
    SEQUENCER_ACTIVATION_BLOCK, SYSTEM_ADDRESS_ACTIVATION_BLOCK,
};
use revm::{
    context_interface::result::{EVMError, ResultAndState},
    primitives::KECCAK_EMPTY,
    state::{Account, Bytecode, EvmState, EvmStorageSlot, TransactionId},
    Database as RevmDatabase,
};

#[cfg(not(feature = "std"))]
use alloc as std;
use std::{string::String, vec::Vec};

use crate::{MegaSpecId, SystemContractSpec, MEGA_SYSTEM_ADDRESS};

/// The address of the `SequencerRegistry` system contract.
pub const SEQUENCER_REGISTRY_ADDRESS: Address =
    address!("0x6342000000000000000000000000000000000006");

/// The code of the `SequencerRegistry` contract (version 1.0.0, pre-Rex6).
pub use mega_system_contracts::sequencer_registry::V1_0_0_CODE as SEQUENCER_REGISTRY_CODE;

/// The code hash of the `SequencerRegistry` contract (version 1.0.0, pre-Rex6).
pub use mega_system_contracts::sequencer_registry::V1_0_0_CODE_HASH as SEQUENCER_REGISTRY_CODE_HASH;

/// The code of the `SequencerRegistry` contract (version 2.0.0, Rex6+).
/// This version requires an EIP-712 possession proof by the new sequencer key and a minimum
/// scheduling-to-activation delay when scheduling a sequencer change.
pub use mega_system_contracts::sequencer_registry::V2_0_0_CODE as SEQUENCER_REGISTRY_CODE_REX6;

/// The code hash of the `SequencerRegistry` contract (version 2.0.0, Rex6+).
pub use mega_system_contracts::sequencer_registry::V2_0_0_CODE_HASH as SEQUENCER_REGISTRY_CODE_HASH_REX6;

pub use mega_system_contracts::sequencer_registry::ISequencerRegistry;

/// Plain bootstrap data seeded into the `SequencerRegistry` on its first deploy.
///
/// The initial system address is not part of the seed: it is fixed to [`MEGA_SYSTEM_ADDRESS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequencerRegistrySeed {
    /// The initial sequencer (mini-block signing key); must be non-zero.
    pub initial_sequencer: Address,
    /// The initial registry admin; must be non-zero.
    pub initial_admin: Address,
    /// The v2.0.0 minimum rotation delay in blocks. Required when the spec reaches
    /// [`MegaSpecId::REX6`]; must be non-zero.
    pub min_rotation_delay: Option<u64>,
}

/// Error from a `SequencerRegistry` pre-block operation.
#[derive(Debug, thiserror::Error)]
pub enum SequencerRegistryError<DbErr = String> {
    /// The database failed to serve a read.
    #[error("database error: {0}")]
    Database(DbErr),
    /// A spec-required `SequencerRegistry` configuration parameter was not provided.
    #[error("{0}")]
    MissingConfig(String),
    /// The pre-block `applyPendingChanges()` system call failed before producing an execution
    /// result (for example, an EVM execution error or a storage/SALT lookup error surfaced as
    /// `EVMError::Custom`).
    #[error("SequencerRegistry applyPendingChanges() system call failed: {0}")]
    SystemCallFailed(String),
    /// The pre-block `applyPendingChanges()` system call executed but reverted or halted.
    #[error("SequencerRegistry applyPendingChanges() reverted or halted")]
    SystemCallReverted,
    /// The registry state or bootstrap seed violates a pre-block validation invariant.
    #[error("{0}")]
    Validation(String),
}

/// Encodes an address into its `U256` storage representation (standard Solidity address-in-slot).
fn address_to_storage_value(address: Address) -> U256 {
    U256::from_be_bytes(address.into_word().0)
}

/// Reads a committed `SequencerRegistry` storage slot.
fn read_registry_storage<DB: Database>(
    db: &mut DB,
    slot: U256,
) -> Result<U256, SequencerRegistryError<DB::Error>> {
    RevmDatabase::storage(db, SEQUENCER_REGISTRY_ADDRESS, slot)
        .map_err(SequencerRegistryError::Database)
}

/// Returns whether a pending role change is due and records every storage read into the witness
/// account.
fn is_role_due<DB: Database>(
    db: &mut DB,
    account: &mut Account,
    pending_slot: U256,
    activation_slot: U256,
    block_number: u64,
) -> Result<bool, SequencerRegistryError<DB::Error>> {
    let pending = read_registry_storage(db, pending_slot)?;
    // Read-only witness entry: record the slot access without marking it as changed.
    account.storage.insert(pending_slot, EvmStorageSlot::new(pending, TransactionId::ZERO));
    if pending.is_zero() {
        return Ok(false);
    }

    let activation_block = read_registry_storage(db, activation_slot)?;
    account
        .storage
        .insert(activation_slot, EvmStorageSlot::new(activation_block, TransactionId::ZERO));

    Ok(block_number >= activation_block.saturating_to::<u64>())
}

/// Deploys the `SequencerRegistry` contract and seeds initial storage.
///
/// The installed bytecode depends on `spec`:
/// - Rex5 (pre-Rex6): v1.0.0.
/// - Rex6+: v2.0.0 (rotation hardening: EIP-712 possession proof + minimum rotation delay).
///
/// On first deploy, writes the flat storage slots:
/// - `_currentSystemAddress`, `_currentSequencer`, `_admin`
/// - `_initialSystemAddress`, `_initialSequencer`, `_initialFromBlock`
/// - `_minRotationDelay` (v2.0.0 only)
///
/// At the Rex6 boundary, an already-deployed v1.0.0 registry is upgraded **in place**: the
/// bytecode is swapped to v2.0.0 and only the new `_minRotationDelay` slot is written, while
/// all live state (roles, pending changes, histories) is preserved. A pending sequencer change
/// scheduled under v1.0.0 therefore still activates normally under v2.0.0.
///
/// The dynamic change-history arrays remain empty on bootstrap and grow only when
/// `applyPendingChanges()` commits a due change.
/// If already deployed with the correct code hash, returns the account as-is.
///
/// From Rex5 on, a seed field the spec uses that is zero is a
/// [`SequencerRegistryError::Validation`], and a missing rotation delay from Rex6 on is a
/// [`SequencerRegistryError::MissingConfig`], also when the registry is already deployed.
pub fn transact_deploy_sequencer_registry<DB: Database>(
    spec: MegaSpecId,
    current_block_number: u64,
    seed: &SequencerRegistrySeed,
    db: &mut DB,
) -> Result<Option<EvmState>, SequencerRegistryError<DB::Error>> {
    // Gate and bytecode selection follow the scheduled spec, not per-fork registration:
    // a registry once deployed stays deployed through a spec rollback, and a config that
    // schedules only a later fork must still get the Rex5 bootstrap.
    if !spec.reaches(MegaSpecId::REX5) {
        return Ok(None);
    }

    if seed.initial_sequencer.is_zero() {
        return Err(SequencerRegistryError::Validation(
            "SequencerRegistrySeed initial sequencer must not be zero".into(),
        ));
    }
    if seed.initial_admin.is_zero() {
        return Err(SequencerRegistryError::Validation(
            "SequencerRegistrySeed initial admin must not be zero".into(),
        ));
    }

    // Select the bytecode version and, for v2.0.0, resolve the seeded minimum rotation delay.
    // The rotation delay is required as soon as Rex6 is active: failing fast here surfaces a
    // misconfigured chain at the activation block instead of deploying an unseeded registry.
    let rex6 = spec.reaches(MegaSpecId::REX6);
    let (target_code, target_code_hash) = if rex6 {
        (SEQUENCER_REGISTRY_CODE_REX6, SEQUENCER_REGISTRY_CODE_HASH_REX6)
    } else {
        (SEQUENCER_REGISTRY_CODE, SEQUENCER_REGISTRY_CODE_HASH)
    };
    let min_rotation_delay = if rex6 {
        let delay = seed.min_rotation_delay.ok_or_else(|| {
            SequencerRegistryError::MissingConfig(
                "Rex6 active but SequencerRegistryRex6Config not configured".into(),
            )
        })?;
        if delay == 0 {
            return Err(SequencerRegistryError::Validation(
                "SequencerRegistrySeed minimum rotation delay must not be zero".into(),
            ));
        }
        Some(U256::from(delay))
    } else {
        None
    };

    // Guard against silently overwriting a foreign stateful contract, and handle
    // the Rex6 v1.0.0 → v2.0.0 in-place upgrade. Both are specific to the registry
    // (which carries change history); the generic deploy below otherwise
    // overwrites bytecode in place.
    let existing_info =
        db.basic(SEQUENCER_REGISTRY_ADDRESS).map_err(SequencerRegistryError::Database)?;
    if let Some(account_info) = existing_info {
        if rex6 && account_info.code_hash == SEQUENCER_REGISTRY_CODE_HASH {
            // Rex6 boundary: in-place, storage-preserving v1.0.0 → v2.0.0 upgrade. The account
            // is intentionally NOT marked created (that would clear live roles, pending changes
            // and histories on commit), so it cannot go through the generic force-create
            // deploy below; the only storage write is the new `_minRotationDelay` slot, which
            // no v1.0.0 code path has ever touched.
            let mut acc_info = account_info;
            acc_info.code_hash = target_code_hash;
            acc_info.code = Some(Bytecode::new_raw(target_code));

            let mut revm_acc: Account = acc_info.into();
            revm_acc.mark_touch();

            let original = read_registry_storage(db, MIN_ROTATION_DELAY)?;
            let delay = min_rotation_delay.expect("Rex6 upgrade path implies Rex6 params");
            revm_acc.storage.insert(
                MIN_ROTATION_DELAY,
                EvmStorageSlot::new_changed(original, delay, TransactionId::ZERO),
            );

            return Ok(Some(EvmState::from_iter([(SEQUENCER_REGISTRY_ADDRESS, revm_acc)])));
        }
        if account_info.code_hash != target_code_hash && account_info.code_hash != KECCAK_EMPTY {
            return Err(SequencerRegistryError::Validation(format!(
                "SequencerRegistry at {} has unexpected code hash {} (expected {}); \
                 refusing to overwrite stateful contract storage without migration",
                SEQUENCER_REGISTRY_ADDRESS, account_info.code_hash, target_code_hash,
            )));
        }
    }

    // Seed initial storage (flat slots only, no dynamic arrays).
    // The initial system address is fixed to MEGA_SYSTEM_ADDRESS at genesis — see
    // [`SequencerRegistrySeed`].
    let initial_system_address = address_to_storage_value(MEGA_SYSTEM_ADDRESS);
    let initial_sequencer = address_to_storage_value(seed.initial_sequencer);
    let initial_admin = address_to_storage_value(seed.initial_admin);
    let initial_from_block = U256::from(current_block_number);
    let mut slots = Vec::from([
        (CURRENT_SYSTEM_ADDRESS, initial_system_address),
        (CURRENT_SEQUENCER, initial_sequencer),
        (ADMIN, initial_admin),
        (INITIAL_SYSTEM_ADDRESS, initial_system_address),
        (INITIAL_SEQUENCER, initial_sequencer),
        (INITIAL_FROM_BLOCK, initial_from_block),
    ]);
    // v2.0.0 fresh deploys additionally seed the minimum rotation delay.
    if let Some(delay) = min_rotation_delay {
        slots.push((MIN_ROTATION_DELAY, delay));
    }

    // The registry is always a fresh, seeded deploy (force_create), and the
    // generic deploy returns the account read-only when it is already present
    // with the matching code hash. (The Rex6 storage-preserving upgrade never
    // reaches this point — it is handled above.)
    let spec = SystemContractSpec::new(SEQUENCER_REGISTRY_ADDRESS, target_code, target_code_hash)
        .with_seed(slots)
        .with_force_create_on_upgrade(true);
    let state = crate::transact_deploy(db, &spec).map_err(SequencerRegistryError::Database)?;
    Ok(Some(state))
}

/// Returns `(due, witness_state)` where `due` indicates whether the caller should issue
/// the pre-block `applyPendingChanges()` system call.
///
/// The returned `EvmState` captures all reads (account + storage slots) as a witness record.
/// The executor MUST push this into outcomes regardless of `due` so that the reads enter the
/// stateless witness: the witness-recording state hook lives on the revm `State` database and
/// fires from inside `DatabaseCommit::commit`, so an outcome that is never committed is never
/// recorded.
pub fn is_apply_pending_changes_due<DB: Database>(
    db: &mut DB,
    block_number: u64,
) -> Result<(bool, EvmState), SequencerRegistryError<DB::Error>> {
    let Some(info) =
        db.basic(SEQUENCER_REGISTRY_ADDRESS).map_err(SequencerRegistryError::Database)?
    else {
        // Account does not exist — record a not-existing account entry for the witness.
        let account = Account::new_not_existing(TransactionId::ZERO);
        let state = EvmState::from_iter([(SEQUENCER_REGISTRY_ADDRESS, account)]);
        return Ok((false, state));
    };

    // Account exists — build a read-only account entry to record all slot reads.
    let mut account = Account::from(info);

    let system_address_due = is_role_due(
        db,
        &mut account,
        PENDING_SYSTEM_ADDRESS,
        SYSTEM_ADDRESS_ACTIVATION_BLOCK,
        block_number,
    )?;
    let sequencer_due =
        is_role_due(db, &mut account, PENDING_SEQUENCER, SEQUENCER_ACTIVATION_BLOCK, block_number)?;

    let state = EvmState::from_iter([(SEQUENCER_REGISTRY_ADDRESS, account)]);
    Ok((system_address_due || sequencer_due, state))
}

/// Executes the pre-block `applyPendingChanges()` system call on the `SequencerRegistry`.
///
/// This single system call applies both the system address change and the sequencer
/// change if they are due in the current block.
/// Caller should gate this with [`is_apply_pending_changes_due`] to avoid an EVM
/// call on every block.
///
/// The system call is issued with `max(block.gas_limit, SYSTEM_CALL_GAS_LIMIT_FLOOR)`
/// instead of the upstream-fixed 30M. `applyPendingChanges()` writes role-rotation
/// slots whose actual cost depends on REX dynamic storage gas, so the upstream default
/// is no longer guaranteed to be enough on activation blocks.
///
/// A database failure during the call is [`SequencerRegistryError::Database`]; any other EVM
/// failure is [`SequencerRegistryError::SystemCallFailed`] (including a slot read that fails
/// inside `SSTORE` and, before `REX6`, a failed SALT bucket-capacity lookup, which the EVM
/// reports as [`EVMError::Custom`] with only a message); and a call that reverts or halts is
/// [`SequencerRegistryError::SystemCallReverted`].
pub fn transact_apply_pending_changes<DB, INSP, ExtEnvs>(
    evm: &mut crate::MegaEvm<DB, INSP, ExtEnvs>,
) -> Result<ResultAndState<crate::MegaHaltReason>, SequencerRegistryError<DB::Error>>
where
    DB: alloy_evm::Database,
    ExtEnvs: crate::ExternalEnvTypes,
{
    let calldata = ISequencerRegistry::applyPendingChangesCall {}.abi_encode();
    let gas_limit =
        evm.block_env_ref().gas_limit.max(crate::constants::rex5::SYSTEM_CALL_GAS_LIMIT_FLOOR);
    let result_and_state = match evm.transact_system_call_with_gas_limit(
        alloy_eips::eip4788::SYSTEM_ADDRESS,
        SEQUENCER_REGISTRY_ADDRESS,
        Bytes::from(calldata),
        gas_limit,
    ) {
        Ok(res) => res,
        Err(EVMError::Database(e)) => return Err(SequencerRegistryError::Database(e)),
        Err(e) => return Err(SequencerRegistryError::SystemCallFailed(format!("{e}"))),
    };

    if !result_and_state.result.is_success() {
        return Err(SequencerRegistryError::SystemCallReverted);
    }

    Ok(result_and_state)
}

/// Resolves the current system address.
///
/// Must be called after `commit_system_call_outcomes()` so that `SequencerRegistry` is
/// already deployed and its storage committed.
///
/// - Pre-REX5: returns `(MEGA_SYSTEM_ADDRESS, None)`.
/// - REX5: reads `_currentSystemAddress` from committed registry storage.
///
/// The single `spec` is read through two projections that answer different questions:
/// `is_enabled` (behavior) gates whether dynamic system-address resolution applies — an alias
/// window whose behavior projects below REX5 returns [`MEGA_SYSTEM_ADDRESS`] again — while
/// `reaches` (position) selects which registry bytecode version the pre-block deploy installed,
/// which a rollback does not change.
///
/// The optional `EvmState` captures account + slot reads as a witness record.
/// The executor MUST commit this via `db.commit()`: the commit is what fires the
/// witness-recording state hook installed on the revm `State` database.
pub fn resolve_system_address<DB: Database>(
    spec: MegaSpecId,
    db: &mut DB,
) -> Result<(Address, Option<EvmState>), SequencerRegistryError<DB::Error>> {
    // One spec, two projections: `is_enabled` (behavior) gates whether dynamic resolution
    // applies at all; `reaches` (position) selects the installed bytecode version below.
    if !spec.is_enabled(MegaSpecId::REX5) {
        return Ok((MEGA_SYSTEM_ADDRESS, None));
    }

    // Unreachable: deploy always runs and commits before resolve.
    let Some(info) =
        db.basic(SEQUENCER_REGISTRY_ADDRESS).map_err(SequencerRegistryError::Database)?
    else {
        return Err(SequencerRegistryError::Validation(
            "Rex5 active but SequencerRegistry account does not exist".into(),
        ));
    };

    // Unreachable: deploy verifies the code hash before seeding storage. The expected version
    // follows the scheduled spec, matching what the pre-block deploy installed: the
    // bytecode was already swapped to v2.0.0 at the Rex6 activation block, so an exact match
    // holds on every block.
    let expected_code_hash = if spec.reaches(MegaSpecId::REX6) {
        SEQUENCER_REGISTRY_CODE_HASH_REX6
    } else {
        SEQUENCER_REGISTRY_CODE_HASH
    };
    if info.code_hash != expected_code_hash {
        return Err(SequencerRegistryError::Validation(format!(
            "SequencerRegistry code hash mismatch: expected {}, got {}",
            expected_code_hash, info.code_hash
        )));
    }

    // Build read-only witness: account entry + slot read.
    let mut account = Account::from(info);
    let value = read_registry_storage(db, CURRENT_SYSTEM_ADDRESS)?;
    // Read-only witness entry: record the slot access without marking it as changed.
    account.storage.insert(CURRENT_SYSTEM_ADDRESS, EvmStorageSlot::new(value, TransactionId::ZERO));

    // Unreachable: deploy seeds a non-zero initial system address.
    if value.is_zero() {
        return Err(SequencerRegistryError::Validation(
            "SequencerRegistry deployed but _currentSystemAddress is zero".into(),
        ));
    }

    let state = EvmState::from_iter([(SEQUENCER_REGISTRY_ADDRESS, account)]);

    Ok((Address::from_word(value.into()), Some(state)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloy_primitives::{address, keccak256, B256};
    use mega_system_contracts::sequencer_registry::storage_slots::PENDING_ADMIN;
    use revm::{
        context::BlockEnv,
        database::{InMemoryDB, State},
        state::{AccountInfo, Bytecode},
    };

    const TEST_SEQUENCER: Address = address!("0xBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB");
    const TEST_ADMIN: Address = address!("0xCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC");
    /// A non-system test address, used as a stand-in for a `_currentSystemAddress` that has
    /// already been rotated away from the genesis `MEGA_SYSTEM_ADDRESS`. Distinct from
    /// genesis so tests can tell the two apart.
    const TEST_SYSTEM_ADDRESS: Address = address!("0xA887dCB9D5f39Ef79272801d05Abdf707CFBbD1d");

    const TEST_MIN_ROTATION_DELAY: u64 = 100;

    fn test_seed() -> SequencerRegistrySeed {
        SequencerRegistrySeed {
            initial_sequencer: TEST_SEQUENCER,
            initial_admin: TEST_ADMIN,
            min_rotation_delay: None,
        }
    }

    fn test_rex6_seed() -> SequencerRegistrySeed {
        SequencerRegistrySeed { min_rotation_delay: Some(TEST_MIN_ROTATION_DELAY), ..test_seed() }
    }

    #[test]
    fn test_code_hash_matches() {
        assert_eq!(keccak256(&SEQUENCER_REGISTRY_CODE), SEQUENCER_REGISTRY_CODE_HASH);
        assert_eq!(keccak256(&SEQUENCER_REGISTRY_CODE_REX6), SEQUENCER_REGISTRY_CODE_HASH_REX6);
        assert_ne!(SEQUENCER_REGISTRY_CODE_HASH, SEQUENCER_REGISTRY_CODE_HASH_REX6);
    }

    /// Verifies that Rust slot constants match the Solidity storage layout.
    /// These values come from `forge inspect SequencerRegistry storage-layout`.
    /// If the Solidity field order changes, this test MUST be updated.
    #[test]
    fn test_slot_constants_match_solidity_layout() {
        assert_eq!(CURRENT_SYSTEM_ADDRESS, U256::from(0), "_currentSystemAddress = slot 0");
        assert_eq!(CURRENT_SEQUENCER, U256::from(1), "_currentSequencer = slot 1");
        assert_eq!(ADMIN, U256::from(2), "_admin = slot 2");
        assert_eq!(PENDING_ADMIN, U256::from(3), "_pendingAdmin = slot 3");
        assert_eq!(INITIAL_SYSTEM_ADDRESS, U256::from(4), "_initialSystemAddress = slot 4");
        assert_eq!(INITIAL_SEQUENCER, U256::from(5), "_initialSequencer = slot 5");
        assert_eq!(INITIAL_FROM_BLOCK, U256::from(6), "_initialFromBlock = slot 6");
        assert_eq!(PENDING_SYSTEM_ADDRESS, U256::from(7), "_pendingSystemAddress = slot 7");
        assert_eq!(
            SYSTEM_ADDRESS_ACTIVATION_BLOCK,
            U256::from(8),
            "_systemAddressActivationBlock = slot 8"
        );
        assert_eq!(PENDING_SEQUENCER, U256::from(9), "_pendingSequencer = slot 9");
        assert_eq!(
            SEQUENCER_ACTIVATION_BLOCK,
            U256::from(10),
            "_sequencerActivationBlock = slot 10"
        );
        // Slots 11 (_systemAddressHistory) and 12 (_sequencerHistory) are dynamic arrays.
        assert_eq!(MIN_ROTATION_DELAY, U256::from(13), "_minRotationDelay = slot 13 (v2.0.0+)");
    }

    #[test]
    fn test_deploy_requires_rex5() {
        let mut db = InMemoryDB::default();
        let mut state = State::builder().with_database(&mut db).build();

        let result = transact_deploy_sequencer_registry(
            MegaSpecId::EQUIVALENCE,
            1000,
            &test_seed(),
            &mut state,
        )
        .unwrap();
        assert_eq!(result, None);
    }

    #[test]
    fn test_deploy_seeds_storage() {
        let mut db = InMemoryDB::default();
        let mut state = State::builder().with_database(&mut db).build();

        let result =
            transact_deploy_sequencer_registry(MegaSpecId::REX5, 1000, &test_seed(), &mut state)
                .unwrap()
                .unwrap();

        let account = result.get(&SEQUENCER_REGISTRY_ADDRESS).unwrap();
        assert!(account.is_created());
        assert_eq!(account.info.code_hash, SEQUENCER_REGISTRY_CODE_HASH);
        assert_eq!(account.storage.len(), 6, "should write exactly 6 flat slots");

        assert_eq!(
            account.storage.get(&CURRENT_SYSTEM_ADDRESS).unwrap().present_value(),
            U256::from_be_bytes(MEGA_SYSTEM_ADDRESS.into_word().0),
            "initial system address is hardcoded to MEGA_SYSTEM_ADDRESS",
        );
        assert_eq!(
            account.storage.get(&INITIAL_SYSTEM_ADDRESS).unwrap().present_value(),
            U256::from_be_bytes(MEGA_SYSTEM_ADDRESS.into_word().0),
            "_initialSystemAddress is hardcoded to MEGA_SYSTEM_ADDRESS",
        );
        assert_eq!(
            account.storage.get(&CURRENT_SEQUENCER).unwrap().present_value(),
            U256::from_be_bytes(TEST_SEQUENCER.into_word().0),
        );
        assert_eq!(
            account.storage.get(&ADMIN).unwrap().present_value(),
            U256::from_be_bytes(TEST_ADMIN.into_word().0),
        );
        assert_eq!(
            account.storage.get(&INITIAL_FROM_BLOCK).unwrap().present_value(),
            U256::from(1000),
        );
    }

    #[test]
    fn test_deploy_is_idempotent() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let result =
            transact_deploy_sequencer_registry(MegaSpecId::REX5, 2000, &test_seed(), &mut state)
                .unwrap()
                .unwrap();

        let account = result.get(&SEQUENCER_REGISTRY_ADDRESS).unwrap();
        assert!(!account.is_created(), "idempotent deploy should not re-create");
        assert!(account.storage.is_empty(), "idempotent deploy should not write storage");
    }

    #[test]
    fn test_deploy_wrong_existing_code_hash_returns_error() {
        let wrong_code = Bytecode::new_raw(Bytes::from_static(&[0x60, 0x00]));
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: wrong_code.hash_slow(),
                code: Some(wrong_code),
                ..Default::default()
            },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let err =
            transact_deploy_sequencer_registry(MegaSpecId::REX5, 2000, &test_seed(), &mut state)
                .expect_err("wrong code hash must fail closed");

        let msg = err.to_string();
        assert!(msg.contains("unexpected code hash"), "unexpected message: {msg}");
        assert!(msg.contains("refusing to overwrite"), "unexpected message: {msg}");
    }

    #[test]
    fn test_deploy_on_top_of_eoa_with_balance() {
        let mut db = InMemoryDB::default();
        // Simulate an EOA that received ETH before Rex5.
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                balance: U256::from(1_000_000),
                ..Default::default() // code_hash = KECCAK_EMPTY
            },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let result =
            transact_deploy_sequencer_registry(MegaSpecId::REX5, 1000, &test_seed(), &mut state)
                .unwrap()
                .unwrap();

        let account = result.get(&SEQUENCER_REGISTRY_ADDRESS).unwrap();
        assert!(account.is_created());
        assert_eq!(account.info.code_hash, SEQUENCER_REGISTRY_CODE_HASH);
        // Pre-existing balance is preserved.
        assert_eq!(account.info.balance, U256::from(1_000_000));
    }

    #[test]
    fn test_deploy_fresh_at_rex6_seeds_v2_with_min_rotation_delay() {
        let mut db = InMemoryDB::default();
        let mut state = State::builder().with_database(&mut db).build();

        let result = transact_deploy_sequencer_registry(
            MegaSpecId::REX6,
            1000,
            &test_rex6_seed(),
            &mut state,
        )
        .unwrap()
        .unwrap();

        let account = result.get(&SEQUENCER_REGISTRY_ADDRESS).unwrap();
        assert!(account.is_created());
        assert_eq!(account.info.code_hash, SEQUENCER_REGISTRY_CODE_HASH_REX6);
        assert_eq!(
            account.storage.len(),
            7,
            "fresh Rex6 deploy writes the 6 bootstrap slots plus _minRotationDelay"
        );
        assert_eq!(
            account.storage.get(&MIN_ROTATION_DELAY).unwrap().present_value(),
            U256::from(TEST_MIN_ROTATION_DELAY),
        );
        assert_eq!(
            account.storage.get(&ADMIN).unwrap().present_value(),
            U256::from_be_bytes(TEST_ADMIN.into_word().0),
        );
        assert_eq!(
            account.storage.get(&INITIAL_FROM_BLOCK).unwrap().present_value(),
            U256::from(1000),
        );
    }

    #[test]
    fn test_deploy_rex6_upgrades_v1_in_place_preserving_storage() {
        // A live V1 registry with a pending sequencer change and a non-empty history. The Rex6
        // upgrade must swap only the bytecode and write only the new _minRotationDelay slot.
        let pending_sequencer = address!("0x1111111111111111111111111111111111111111");
        let sequencer_history_length_slot = U256::from(12);

        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            CURRENT_SEQUENCER,
            TEST_SEQUENCER.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            PENDING_SEQUENCER,
            pending_sequencer.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            SEQUENCER_ACTIVATION_BLOCK,
            U256::from(2000),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            sequencer_history_length_slot,
            U256::from(1),
        )
        .unwrap();
        let mut state = State::builder().with_database(&mut db).build();

        let result = transact_deploy_sequencer_registry(
            MegaSpecId::REX6,
            1500,
            &test_rex6_seed(),
            &mut state,
        )
        .unwrap()
        .unwrap();

        let account = result.get(&SEQUENCER_REGISTRY_ADDRESS).unwrap();
        assert!(!account.is_created(), "in-place upgrade must not recreate the account");
        assert!(account.is_touched());
        assert_eq!(account.info.code_hash, SEQUENCER_REGISTRY_CODE_HASH_REX6);
        assert_eq!(account.storage.len(), 1, "only _minRotationDelay is written on upgrade");
        let slot = account.storage.get(&MIN_ROTATION_DELAY).unwrap();
        assert_eq!(slot.original_value(), U256::ZERO);
        assert_eq!(slot.present_value(), U256::from(TEST_MIN_ROTATION_DELAY));

        // After commit, the live pre-upgrade storage must be intact next to the new slot.
        revm::DatabaseCommit::commit(&mut state, result);
        assert_eq!(
            read_registry_storage(&mut state, PENDING_SEQUENCER).unwrap(),
            U256::from_be_bytes(pending_sequencer.into_word().0),
        );
        assert_eq!(
            read_registry_storage(&mut state, SEQUENCER_ACTIVATION_BLOCK).unwrap(),
            U256::from(2000),
        );
        assert_eq!(
            read_registry_storage(&mut state, sequencer_history_length_slot).unwrap(),
            U256::from(1),
        );
        assert_eq!(
            read_registry_storage(&mut state, MIN_ROTATION_DELAY).unwrap(),
            U256::from(TEST_MIN_ROTATION_DELAY),
        );
        assert_eq!(
            read_registry_storage(&mut state, CURRENT_SEQUENCER).unwrap(),
            U256::from_be_bytes(TEST_SEQUENCER.into_word().0),
        );
    }

    #[test]
    fn test_deploy_rex6_is_idempotent_when_v2_present() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH_REX6,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE_REX6)),
                ..Default::default()
            },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let result = transact_deploy_sequencer_registry(
            MegaSpecId::REX6,
            2000,
            &test_rex6_seed(),
            &mut state,
        )
        .unwrap()
        .unwrap();

        let account = result.get(&SEQUENCER_REGISTRY_ADDRESS).unwrap();
        assert!(!account.is_created(), "idempotent deploy should not re-create");
        assert!(!account.is_touched(), "idempotent deploy should not touch the account");
        assert!(account.storage.is_empty(), "idempotent deploy should not write storage");
    }

    #[test]
    fn test_deploy_rex6_missing_config_errors() {
        // Rex6 active but the seed carries no rotation delay: deploy must fail fast instead of
        // installing a v2.0.0 registry with an unseeded _minRotationDelay.
        let mut db = InMemoryDB::default();
        let mut state = State::builder().with_database(&mut db).build();

        let err =
            transact_deploy_sequencer_registry(MegaSpecId::REX6, 1000, &test_seed(), &mut state)
                .expect_err("missing Rex6 params must fail closed");
        assert!(
            matches!(err, SequencerRegistryError::MissingConfig(_)),
            "expected MissingConfig, got: {err:?}"
        );
        assert_eq!(err.to_string(), "Rex6 active but SequencerRegistryRex6Config not configured");
    }

    /// Every field of the seed is checked in every build, before anything is read or deployed.
    #[test]
    fn test_deploy_rejects_a_zero_seed_field() {
        let zero_sequencer =
            SequencerRegistrySeed { initial_sequencer: Address::ZERO, ..test_rex6_seed() };
        let zero_admin = SequencerRegistrySeed { initial_admin: Address::ZERO, ..test_rex6_seed() };
        let zero_delay = SequencerRegistrySeed { min_rotation_delay: Some(0), ..test_rex6_seed() };
        for (spec, seed, message) in [
            (
                MegaSpecId::REX5,
                zero_sequencer,
                "SequencerRegistrySeed initial sequencer must not be zero",
            ),
            (
                MegaSpecId::REX6,
                zero_sequencer,
                "SequencerRegistrySeed initial sequencer must not be zero",
            ),
            (MegaSpecId::REX5, zero_admin, "SequencerRegistrySeed initial admin must not be zero"),
            (MegaSpecId::REX6, zero_admin, "SequencerRegistrySeed initial admin must not be zero"),
            (
                MegaSpecId::REX6,
                zero_delay,
                "SequencerRegistrySeed minimum rotation delay must not be zero",
            ),
        ] {
            let mut db = InMemoryDB::default();

            let result = transact_deploy_sequencer_registry(spec, 1000, &seed, &mut db);

            assert!(
                matches!(&result, Err(SequencerRegistryError::Validation(actual)) if actual == message),
                "{spec:?}: {result:?}"
            );
        }
    }

    /// The seed is read only by the specs that use it: nothing before Rex5, and not the rotation
    /// delay before Rex6.
    #[test]
    fn test_deploy_ignores_seed_fields_the_spec_does_not_use() {
        let zero_seed = SequencerRegistrySeed {
            initial_sequencer: Address::ZERO,
            initial_admin: Address::ZERO,
            min_rotation_delay: Some(0),
        };
        let zero_delay = SequencerRegistrySeed { min_rotation_delay: Some(0), ..test_seed() };
        let mut db = InMemoryDB::default();

        let pre_rex5 =
            transact_deploy_sequencer_registry(MegaSpecId::REX4, 1000, &zero_seed, &mut db);
        let rex5 = transact_deploy_sequencer_registry(MegaSpecId::REX5, 1000, &zero_delay, &mut db);

        assert!(matches!(pre_rex5, Ok(None)), "{pre_rex5:?}");
        assert!(matches!(rex5, Ok(Some(_))), "{rex5:?}");
    }

    #[test]
    fn test_deploy_rex6_on_top_of_eoa_with_balance() {
        let mut db = InMemoryDB::default();
        // Simulate an EOA that received ETH before the registry was ever deployed. Even at
        // Rex6 this is a fresh bootstrap, not a storage-preserving upgrade: the full seed
        // (including _minRotationDelay) must be written.
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo { balance: U256::from(1_000_000), ..Default::default() },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let result = transact_deploy_sequencer_registry(
            MegaSpecId::REX6,
            1000,
            &test_rex6_seed(),
            &mut state,
        )
        .unwrap()
        .unwrap();

        let account = result.get(&SEQUENCER_REGISTRY_ADDRESS).unwrap();
        assert!(account.is_created());
        assert_eq!(account.info.code_hash, SEQUENCER_REGISTRY_CODE_HASH_REX6);
        assert_eq!(account.info.balance, U256::from(1_000_000));
        assert_eq!(account.storage.len(), 7);
        assert_eq!(
            account.storage.get(&MIN_ROTATION_DELAY).unwrap().present_value(),
            U256::from(TEST_MIN_ROTATION_DELAY),
        );
    }

    #[test]
    fn test_deploy_rex6_wrong_existing_code_hash_errors() {
        let wrong_code = Bytecode::new_raw(Bytes::from_static(&[0x60, 0x00]));
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: wrong_code.hash_slow(),
                code: Some(wrong_code),
                ..Default::default()
            },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let err = transact_deploy_sequencer_registry(
            MegaSpecId::REX6,
            2000,
            &test_rex6_seed(),
            &mut state,
        )
        .expect_err("wrong code hash must fail closed");

        let msg = err.to_string();
        assert!(msg.contains("unexpected code hash"), "unexpected message: {msg}");
        assert!(msg.contains("refusing to overwrite"), "unexpected message: {msg}");
    }

    #[test]
    fn test_resolve_rex6_expects_v2_code_hash() {
        // A V2 registry resolves normally at REX6.
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH_REX6,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE_REX6)),
                ..Default::default()
            },
        );
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            CURRENT_SYSTEM_ADDRESS,
            TEST_SYSTEM_ADDRESS.into_word().into(),
        )
        .unwrap();
        let mut state = State::builder().with_database(&mut db).build();

        let (addr, witness) = resolve_system_address(MegaSpecId::REX6, &mut state).unwrap();
        assert_eq!(addr, TEST_SYSTEM_ADDRESS);
        assert!(witness.is_some());
    }

    #[test]
    fn test_resolve_rex6_rejects_v1_code_hash() {
        // At REX6 the pre-block deploy has already upgraded the bytecode, so a V1 code hash at
        // resolve time is a broken pipeline and must fail closed.
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            CURRENT_SYSTEM_ADDRESS,
            TEST_SYSTEM_ADDRESS.into_word().into(),
        )
        .unwrap();
        let mut state = State::builder().with_database(&mut db).build();

        let err = resolve_system_address(MegaSpecId::REX6, &mut state)
            .expect_err("V1 code hash at REX6 must fail closed");
        assert!(err.to_string().contains("code hash mismatch"));
    }

    #[test]
    fn test_resolve_pre_rex5_returns_legacy() {
        let mut db = InMemoryDB::default();
        let mut state = State::builder().with_database(&mut db).build();

        let (addr, _) = resolve_system_address(MegaSpecId::REX4, &mut state).unwrap();
        assert_eq!(addr, MEGA_SYSTEM_ADDRESS);
    }

    #[test]
    fn test_resolve_rex5_returns_stored_system_address_with_witness() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            CURRENT_SYSTEM_ADDRESS,
            TEST_SYSTEM_ADDRESS.into_word().into(),
        )
        .unwrap();
        let mut state = State::builder().with_database(&mut db).build();

        let (addr, witness) = resolve_system_address(MegaSpecId::REX5, &mut state).unwrap();
        assert_eq!(addr, TEST_SYSTEM_ADDRESS);

        // Witness must capture the registry account and the CURRENT_SYSTEM_ADDRESS slot.
        let witness = witness.expect("post-deploy resolve must produce witness");
        let acc = witness.get(&SEQUENCER_REGISTRY_ADDRESS).expect("registry account in witness");
        assert_eq!(acc.info.code_hash, SEQUENCER_REGISTRY_CODE_HASH);
        assert!(
            acc.storage.contains_key(&CURRENT_SYSTEM_ADDRESS),
            "witness must include CURRENT_SYSTEM_ADDRESS slot"
        );
        assert_eq!(acc.storage.len(), 1, "witness should contain exactly one slot");
        let slot = acc.storage.get(&CURRENT_SYSTEM_ADDRESS).expect("slot must exist");
        assert!(!slot.is_changed(), "read-only witness slot must not be marked changed");
        assert_eq!(slot.original_value(), slot.present_value());
    }

    #[test]
    fn test_resolve_rex5_zero_slot_errors() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let result = resolve_system_address(MegaSpecId::REX5, &mut state);
        assert!(result.is_err(), "zero _currentSystemAddress should be an error");
    }

    #[test]
    fn test_resolve_rex5_missing_registry_errors() {
        let mut db = InMemoryDB::default();
        let mut state = State::builder().with_database(&mut db).build();

        let err = resolve_system_address(MegaSpecId::REX5, &mut state)
            .expect_err("missing registry at Rex5 must fail closed");
        assert!(err.to_string().contains("does not exist"));
    }

    #[test]
    fn test_resolve_rex5_wrong_code_hash_errors() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: B256::ZERO,
                code: Some(Bytecode::new_raw(Bytes::from_static(&[0x60, 0x00]))),
                ..Default::default()
            },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let err = resolve_system_address(MegaSpecId::REX5, &mut state)
            .expect_err("wrong code hash must fail closed");

        assert!(err.to_string().contains("code hash mismatch"));
    }

    #[test]
    fn test_is_apply_pending_changes_due_no_registry() {
        let mut db = InMemoryDB::default();
        let mut state = State::builder().with_database(&mut db).build();

        let (due, witness) = is_apply_pending_changes_due(&mut state, 1000).unwrap();
        assert!(!due);
        // Witness must contain a not-existing account entry.
        let acc = witness.get(&SEQUENCER_REGISTRY_ADDRESS).expect("witness should exist");
        assert_eq!(acc.status, revm::state::AccountStatus::LoadedAsNotExisting);
        assert!(acc.storage.is_empty(), "no-registry witness should have no slots");
    }

    #[test]
    fn test_is_apply_pending_changes_due_no_pending() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        let mut state = State::builder().with_database(&mut db).build();

        let (due, witness) = is_apply_pending_changes_due(&mut state, 1000).unwrap();
        assert!(!due);
        // Witness must include both PENDING_* slots (both zero = no change pending).
        let acc = witness.get(&SEQUENCER_REGISTRY_ADDRESS).expect("witness should exist");
        assert!(
            acc.storage.contains_key(&PENDING_SYSTEM_ADDRESS),
            "witness must include PENDING_SYSTEM_ADDRESS"
        );
        assert!(
            acc.storage.contains_key(&PENDING_SEQUENCER),
            "witness must include PENDING_SEQUENCER"
        );
        // No activation slots needed because both pending values are zero.
        assert_eq!(acc.storage.len(), 2, "no-pending witness should have exactly 2 slots");
    }

    #[test]
    fn test_is_apply_pending_changes_due_system_address_due() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        let new_addr = address!("0x1111111111111111111111111111111111111111");
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            PENDING_SYSTEM_ADDRESS,
            new_addr.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            SYSTEM_ADDRESS_ACTIVATION_BLOCK,
            U256::from(1000),
        )
        .unwrap();
        // Not yet due at block 999.
        let mut state = State::builder().with_database(&mut db).build();
        let (due, witness) = is_apply_pending_changes_due(&mut state, 999).unwrap();
        assert!(!due, "not yet due");
        let acc = witness.get(&SEQUENCER_REGISTRY_ADDRESS).expect("witness");
        assert!(acc.storage.contains_key(&PENDING_SYSTEM_ADDRESS));
        assert!(acc.storage.contains_key(&SYSTEM_ADDRESS_ACTIVATION_BLOCK));

        // Exactly due at block 1000 (fresh State to avoid cache from prior call).
        let mut state = State::builder().with_database(&mut db).build();
        let (due, witness) = is_apply_pending_changes_due(&mut state, 1000).unwrap();
        assert!(due, "exactly due");
        // Both roles' pending slots are always read into the witness.
        let acc = witness.get(&SEQUENCER_REGISTRY_ADDRESS).expect("witness");
        assert!(acc.storage.contains_key(&PENDING_SYSTEM_ADDRESS));
        assert!(acc.storage.contains_key(&SYSTEM_ADDRESS_ACTIVATION_BLOCK));
        assert!(acc.storage.contains_key(&PENDING_SEQUENCER));
    }

    #[test]
    fn test_is_apply_pending_changes_due_sequencer_due() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        let new_seq = address!("0x2222222222222222222222222222222222222222");
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            PENDING_SEQUENCER,
            new_seq.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            SEQUENCER_ACTIVATION_BLOCK,
            U256::from(500),
        )
        .unwrap();
        let mut state = State::builder().with_database(&mut db).build();

        let (due, witness) = is_apply_pending_changes_due(&mut state, 500).unwrap();
        assert!(due);
        // System address has no pending change (slot is zero) so only PENDING_SYSTEM_ADDRESS
        // is read. Then sequencer path reads PENDING_SEQUENCER + SEQUENCER_ACTIVATION_BLOCK.
        let acc = witness.get(&SEQUENCER_REGISTRY_ADDRESS).expect("witness");
        assert!(acc.storage.contains_key(&PENDING_SYSTEM_ADDRESS));
        assert!(acc.storage.contains_key(&PENDING_SEQUENCER));
        assert!(acc.storage.contains_key(&SEQUENCER_ACTIVATION_BLOCK));
        assert_eq!(acc.storage.len(), 3);
    }

    #[test]
    fn test_is_apply_pending_changes_due_checks_sequencer_when_system_not_due() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        let new_sys = address!("0x1111111111111111111111111111111111111111");
        let new_seq = address!("0x2222222222222222222222222222222222222222");
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            PENDING_SYSTEM_ADDRESS,
            new_sys.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            SYSTEM_ADDRESS_ACTIVATION_BLOCK,
            U256::from(1001),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            PENDING_SEQUENCER,
            new_seq.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            SEQUENCER_ACTIVATION_BLOCK,
            U256::from(1000),
        )
        .unwrap();
        let mut state = State::builder().with_database(&mut db).build();

        let (due, witness) = is_apply_pending_changes_due(&mut state, 1000).unwrap();
        assert!(
            due,
            "sequencer change should still trigger the pre-block call when the system address is not due yet"
        );
        // System address is not due (activation at 1001) but its pending slot + activation
        // slot are still read.  Then the sequencer path reads its own pending + activation.
        let acc = witness.get(&SEQUENCER_REGISTRY_ADDRESS).expect("witness");
        assert!(acc.storage.contains_key(&PENDING_SYSTEM_ADDRESS));
        assert!(acc.storage.contains_key(&SYSTEM_ADDRESS_ACTIVATION_BLOCK));
        assert!(acc.storage.contains_key(&PENDING_SEQUENCER));
        assert!(acc.storage.contains_key(&SEQUENCER_ACTIVATION_BLOCK));
        assert_eq!(acc.storage.len(), 4, "both roles' slots should be in the witness");
        for slot_key in [
            PENDING_SYSTEM_ADDRESS,
            SYSTEM_ADDRESS_ACTIVATION_BLOCK,
            PENDING_SEQUENCER,
            SEQUENCER_ACTIVATION_BLOCK,
        ] {
            let slot = acc.storage.get(&slot_key).expect("slot must exist");
            assert!(!slot.is_changed(), "read-only witness slot must not be marked changed");
            assert_eq!(slot.original_value(), slot.present_value());
        }
    }

    #[test]
    fn test_transact_apply_pending_changes_updates_and_clears_due_roles() {
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );

        let next_system_address = address!("0x1111111111111111111111111111111111111111");
        let next_sequencer = address!("0x2222222222222222222222222222222222222222");

        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            CURRENT_SYSTEM_ADDRESS,
            TEST_SYSTEM_ADDRESS.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            CURRENT_SEQUENCER,
            TEST_SEQUENCER.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            PENDING_SYSTEM_ADDRESS,
            next_system_address.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            SYSTEM_ADDRESS_ACTIVATION_BLOCK,
            U256::from(1000),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            PENDING_SEQUENCER,
            next_sequencer.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            SEQUENCER_ACTIVATION_BLOCK,
            U256::from(1000),
        )
        .unwrap();

        let block =
            BlockEnv { number: U256::from(1000), gas_limit: 30_000_000, ..Default::default() };
        let mut context = crate::MegaContext::new(&mut db, MegaSpecId::REX5).with_block(block);
        context.modify_chain(|chain| {
            chain.operator_fee_scalar = Some(U256::ZERO);
            chain.operator_fee_constant = Some(U256::ZERO);
        });
        let mut evm = crate::MegaEvm::new(context);

        let result =
            transact_apply_pending_changes(&mut evm).expect("applyPendingChanges() should succeed");
        let state = result.state;
        drop(evm);

        revm::DatabaseCommit::commit(&mut db, state);

        assert_eq!(
            revm::Database::storage(&mut db, SEQUENCER_REGISTRY_ADDRESS, CURRENT_SYSTEM_ADDRESS)
                .unwrap(),
            address_to_storage_value(next_system_address),
        );
        assert_eq!(
            revm::Database::storage(&mut db, SEQUENCER_REGISTRY_ADDRESS, CURRENT_SEQUENCER)
                .unwrap(),
            address_to_storage_value(next_sequencer),
        );
        assert_eq!(
            revm::Database::storage(&mut db, SEQUENCER_REGISTRY_ADDRESS, PENDING_SYSTEM_ADDRESS)
                .unwrap(),
            U256::ZERO,
        );
        assert_eq!(
            revm::Database::storage(&mut db, SEQUENCER_REGISTRY_ADDRESS, PENDING_SEQUENCER)
                .unwrap(),
            U256::ZERO,
        );
        assert_eq!(
            revm::Database::storage(
                &mut db,
                SEQUENCER_REGISTRY_ADDRESS,
                SYSTEM_ADDRESS_ACTIVATION_BLOCK,
            )
            .unwrap(),
            U256::ZERO,
        );
        assert_eq!(
            revm::Database::storage(
                &mut db,
                SEQUENCER_REGISTRY_ADDRESS,
                SEQUENCER_ACTIVATION_BLOCK,
            )
            .unwrap(),
            U256::ZERO,
        );
    }

    #[test]
    fn test_transact_apply_pending_changes_uses_block_gas_limit() {
        // Block gas_limit > 30M must be passed through to the system call so that
        // applyPendingChanges() can absorb the variable cost from REX dynamic
        // storage gas instead of being capped at the upstream-fixed 30M.
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );

        let block =
            BlockEnv { number: U256::from(1000), gas_limit: 250_000_000, ..Default::default() };
        let mut context = crate::MegaContext::new(&mut db, MegaSpecId::REX5).with_block(block);
        context.modify_chain(|chain| {
            chain.operator_fee_scalar = Some(U256::ZERO);
            chain.operator_fee_constant = Some(U256::ZERO);
        });
        let mut evm = crate::MegaEvm::new(context);

        transact_apply_pending_changes(&mut evm).expect("system call should succeed");
        assert_eq!(revm::handler::EvmTr::ctx_ref(&evm).tx.base.gas_limit, 250_000_000);
    }

    #[test]
    fn test_transact_apply_pending_changes_respects_30m_floor() {
        // When the block gas limit is below the 30M floor, the system call must
        // still receive at least the historical default budget.
        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );

        let block =
            BlockEnv { number: U256::from(1000), gas_limit: 1_000_000, ..Default::default() };
        let mut context = crate::MegaContext::new(&mut db, MegaSpecId::REX5).with_block(block);
        context.modify_chain(|chain| {
            chain.operator_fee_scalar = Some(U256::ZERO);
            chain.operator_fee_constant = Some(U256::ZERO);
        });
        let mut evm = crate::MegaEvm::new(context);

        transact_apply_pending_changes(&mut evm).expect("system call should succeed");
        assert_eq!(
            revm::handler::EvmTr::ctx_ref(&evm).tx.base.gas_limit,
            crate::constants::rex5::SYSTEM_CALL_GAS_LIMIT_FLOOR,
        );
    }

    #[test]
    fn test_transact_apply_pending_changes_errors_when_registry_reverts() {
        let revert_code = Bytecode::new_legacy(Bytes::from_static(&[0x60, 0x00, 0x60, 0x00, 0xfd]));

        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: revert_code.hash_slow(),
                code: Some(revert_code),
                ..Default::default()
            },
        );

        let block =
            BlockEnv { number: U256::from(1000), gas_limit: 30_000_000, ..Default::default() };
        let mut context = crate::MegaContext::new(&mut db, MegaSpecId::REX5).with_block(block);
        context.modify_chain(|chain| {
            chain.operator_fee_scalar = Some(U256::ZERO);
            chain.operator_fee_constant = Some(U256::ZERO);
        });
        let mut evm = crate::MegaEvm::new(context);

        let err = transact_apply_pending_changes(&mut evm)
            .expect_err("reverting registry bytecode must fail closed");

        assert!(
            matches!(err, SequencerRegistryError::SystemCallReverted),
            "expected SystemCallReverted, got: {err:?}"
        );
        assert_eq!(err.to_string(), "SequencerRegistry applyPendingChanges() reverted or halted");
    }

    #[test]
    fn test_transact_apply_pending_changes_errors_with_system_call_failed() {
        #[derive(Debug, Clone)]
        struct FailingSaltEnv;

        impl crate::SaltEnv for FailingSaltEnv {
            type Error = &'static str;

            fn get_bucket_capacity(&self, _bucket_id: crate::BucketId) -> Result<u64, Self::Error> {
                Err("injected salt lookup failure")
            }

            fn bucket_id_for_account(_account: Address) -> crate::BucketId {
                0
            }

            fn bucket_id_for_slot(_address: Address, _key: U256) -> crate::BucketId {
                0
            }
        }

        let mut db = InMemoryDB::default();
        db.insert_account_info(
            SEQUENCER_REGISTRY_ADDRESS,
            AccountInfo {
                code_hash: SEQUENCER_REGISTRY_CODE_HASH,
                code: Some(Bytecode::new_raw(SEQUENCER_REGISTRY_CODE)),
                ..Default::default()
            },
        );
        let next_system_address = address!("0x1111111111111111111111111111111111111111");
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            CURRENT_SYSTEM_ADDRESS,
            TEST_SYSTEM_ADDRESS.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            PENDING_SYSTEM_ADDRESS,
            next_system_address.into_word().into(),
        )
        .unwrap();
        db.insert_account_storage(
            SEQUENCER_REGISTRY_ADDRESS,
            SYSTEM_ADDRESS_ACTIVATION_BLOCK,
            U256::from(1000),
        )
        .unwrap();

        let block =
            BlockEnv { number: U256::from(1000), gas_limit: 30_000_000, ..Default::default() };
        let external_envs: crate::ExternalEnvs<(FailingSaltEnv, crate::EmptyExternalEnv)> =
            crate::ExternalEnvs { salt_env: FailingSaltEnv, oracle_env: crate::EmptyExternalEnv };
        let mut context = crate::MegaContext::new(&mut db, MegaSpecId::REX5)
            .with_block(block)
            .with_external_envs(external_envs);
        context.modify_chain(|chain| {
            chain.operator_fee_scalar = Some(U256::ZERO);
            chain.operator_fee_constant = Some(U256::ZERO);
        });
        let mut evm = crate::MegaEvm::new(context);

        let err = transact_apply_pending_changes(&mut evm)
            .expect_err("failed SALT lookup must surface as SystemCallFailed");
        assert!(
            matches!(err, SequencerRegistryError::SystemCallFailed(_)),
            "expected SystemCallFailed, got: {err:?}"
        );
        let rendered = err.to_string();
        assert!(
            rendered.starts_with("SequencerRegistry applyPendingChanges() system call failed:"),
            "unexpected message: {rendered}"
        );
        assert!(
            rendered.contains("injected salt lookup failure"),
            "unexpected message: {rendered}"
        );
    }
}
