# Migration guide

## Unreleased

## v1.8.0

The block-level code and the hardfork schedule moved out of `mega-evm` into two new crates: `mega-executor` (block execution) and `mega-hardforks` (hardfork identities and schedules).
EVM behavior is unchanged on every spec: every block executes and commits exactly as before.
Take `mega-evm`, `mega-executor` and `mega-hardforks` from the same tag or rev, then regenerate `Cargo.lock`.
Sections follow the order a migration meets them, and "Behavior changes" at the end lists what compiles but behaves differently.

### Crates and features (`mega-hardforks`, `mega-executor`)

- `mega-hardforks` holds `MegaHardfork`, the `MegaHardforks` trait, `MegaHardforkConfig`, the per-fork params and the mainnet and testnet schedules, and depends on neither `revm` nor `mega-evm`.
- `mega-executor` holds the fork → spec mapping, the block executor, block limits, the chain config, block environment derivation, roots, header assembly and the block-level entry points.
- `mega-evm` depends on neither new crate; `mega-executor` depends on `mega-hardforks`, and on `mega-evm` only with its `evm` feature.
- `mega-executor` features: `evm` (default) adds everything that runs the EVM; `std`; `serde`; `genesis` adds `ChainConfig::from_genesis_json` and implies `serde`; `test-utils`.
- `mega-hardforks` features: `default` is empty (`no_std` by default, `serde` derives always enabled); `std` enables standard-library support (also enabled by `mega-executor/std`).
- `mega-executor/std` enables `mega-evm/std` but not `mega-evm`'s default features, which carry the native crypto backends (`revm/default`, `op-revm/default`); keep a direct `mega-evm` dependency with default features if you relied on them.
- `mega-executor/serde` adds no `Serialize` or `Deserialize` impl to the crate's own types.
- `mega-evm/test-utils` no longer relaxes the block executor's checks; use `mega-executor/test-utils` and the `*_unchecked` constructors instead.

### Moved paths (`mega-evm` → `mega-hardforks`)

- `mega_evm::{MegaHardfork, MegaHardforks, MegaHardforkConfig, ScheduleError}` → `mega_hardforks::{…}`.
- `mega_evm::{SequencerRegistryConfig, SequencerRegistryRex6Config}` → `mega_hardforks::{…}`, built differently (see "Per-fork params").
- `mega_evm::{MAINNET_CHAIN_ID, TESTNET_CHAIN_ID, mainnet_hardforks, testnet_hardforks}` → `mega_hardforks::{…}`.
- `mega_evm::{all_activated_hardforks, hardfork_schedule}` → `mega_hardforks::{…}`; unknown chains still pin `Rex6`.
- `mega_evm::{alloy_hardforks, alloy_op_hardforks}` → `mega_hardforks::{alloy_hardforks, alloy_op_hardforks}`.
- Removed: `mega_evm::{HardforkParams, HardforkParamsError}`; params validate in their constructors and return `mega_hardforks::ParamsError`.
- `MegaHardfork` keeps its variants, its derives (`serde` included), `Hardfork`, `VARIANTS`, `name`, `Display` and `FromStr`.
- `MegaHardfork` is no longer `#[non_exhaustive]`, so a match outside `mega-hardforks` can list every fork without a `_` arm.
  Remove a `_` arm that has become unreachable; a match without one fails to compile when a later release adds a fork.
- New: `MegaHardfork::is_alias()` and `MegaHardfork::genesis_key()`, the fork's genesis JSON key such as `rex5Time`.
- New: `known_hardfork_schedule(chain_id)`, which returns `None` for chains other than mainnet and testnet.

### Moved paths (`mega-evm` → `mega-executor`, `evm` feature)

- `mega_evm::{MegaBlockExecutor, MegaBlockExecutorFactory, MegaBlockExecutionCtx, CommitChanges}` → `mega_executor::{…}`.
- `mega_evm::{BlockLimits, BlockLimiter}` → `mega_executor::{…}`.
- `mega_evm::{MegaTransactionExt, EnrichedMegaTx}` → `mega_executor::{…}`.
- `mega_evm::{MegaTxLimitExceededError, MegaBlockLimitExceededError}` → `mega_executor::{…}`.
- `mega_evm::{StateChangeSource, StateChangePreBlockSource, StateChangePostBlockSource, MegaSystemCallOutcome}` → `mega_executor::{…}`.
- `mega_evm::op_alloy_flz` → `mega_executor::op_alloy_flz`.
- `mega_evm::{BlockMegaTransactionOutcome, MegaBlockTxResult}` → `mega_executor::BlockTxOutcome` (see "Block executor").
- Removed: the type aliases `mega_evm::{BlockExecutor, BlockExecutorFactory}`; name `mega_executor::{MegaBlockExecutor, MegaBlockExecutorFactory}` instead.
- Unchanged: `mega_evm::alloy_evm`, `mega_evm::test_utils`, the other re-exports, and the remaining `mega_evm` type aliases (`Transaction`, `SpecId`, `HaltReason`, `TransactionError`, `Precompiles`, `TxType`, `Instructions`, `Handler`, `Evm`, `EvmFactory`, `Context`).

### Fork → spec mapping (`mega-executor`, `mega-hardforks`)

- `MegaHardfork::spec_id(&self)` → `mega_executor::hardfork_to_spec_id(fork)`, a `const fn`.
- `MegaHardforks::spec_id(&self, ts)` → `mega_executor::spec_id_at(&hardforks, ts)`, or `ChainConfig::spec_id(ts)`.
- New: `mega_executor::spec_id_to_hardfork(spec)`, the inverse, which returns `None` for `EQUIVALENCE`.
- A `MegaHardforks` import used only for the `spec_id` call becomes unused.

### Hardfork schedule (`mega-hardforks`)

`MegaHardforkConfig` now stores the Ethereum, OP and MegaETH forks in typed maps and the per-fork params in typed fields.

- `.with(fork, condition)` → `.with_mega(..)`, `.with_op(..)` or `.with_ethereum(..)`, matching the fork's enum.
- `insert(fork, condition)` → reassign with the matching `with_*` call.
- `get(fork)` → `mega_fork_activation(fork)`, `op_fork_activation(fork)` or `ethereum_fork_activation(fork)` (from `MegaHardforks`, `OpHardforks` and `EthereumHardforks`), which return `ForkCondition::Never` by value for an absent fork instead of `None`.
- `MegaHardforkConfig::from(iter)` → `MegaHardforkConfig::empty()` followed by `with_*` calls.
  `from` kept the first entry of a fork listed twice; the `with_*` calls keep the last.
- `with_*(fork, ForkCondition::Never)` removes the fork.
- `with_all_activated_through(spec: MegaSpecId)` → `with_all_activated_through(fork: Option<MegaHardfork>)`; convert with `spec_id_to_hardfork(spec)`, and `None` schedules no MegaETH fork.
- `MegaHardforks` trait: removed `spec_id`, `fork_params` and `fork_params_any`; added `has_reached(fork, ts)` and the required methods `sequencer_registry_config()` and `sequencer_registry_rex6_config()`.
- `MegaHardforks` implementors drop `fork_params_any` and implement the two required methods, usually as `self.<field>.as_ref()`.
- New: `MegaHardforkConfig::empty()`, a config with no fork at all, and `MegaHardforkConfig::from_hardforks(&hardforks)`, which materializes a config from any `MegaHardforks` implementation.
- New: `MegaHardforkConfig` implements `PartialEq` and `Eq`.

### Per-fork params (`mega-hardforks`)

- `.with_params(p)` → `.with_sequencer_registry(p)` or `.with_sequencer_registry_rex6(p)`, which take validated params, need no fork entry and never panic.
- `fork_params::<SequencerRegistryConfig>()` → `sequencer_registry_config()`.
- `fork_params::<SequencerRegistryRex6Config>()` → `sequencer_registry_rex6_config()`.
- `SequencerRegistryConfig { rex5_initial_sequencer, rex5_initial_admin }` → `SequencerRegistryConfig::new(sequencer, admin)?`, which returns `ParamsError::{ZeroInitialSequencer, ZeroInitialAdmin}`; read it with `initial_sequencer()` and `initial_admin()`.
- `SequencerRegistryRex6Config { rex6_min_rotation_delay }` → `SequencerRegistryRex6Config::new(NonZeroU64)`; read it with `min_rotation_delay()`, a `NonZeroU64`.
- Removed: `HardforkParams::validate()`; an invalid config can no longer be built, so handle `ParamsError` (or a zero `NonZeroU64`) where you build it.
- A decoder that reads the rotation delay as a plain integer reports a zero as `ParamsError::ZeroMinRotationDelay`.

### System-contract and EVM helpers (`mega-evm`)

The system-contract helpers no longer read a hardfork schedule: resolve the spec once with `spec_id_at(&hardforks, ts)` and pass it.

- `flat_system_contract_specs(hardforks, ts)` → `flat_system_contract_specs(spec)`.
- `transact_deploy_oracle_contract`, `transact_deploy_high_precision_timestamp_oracle`, `transact_deploy_keyless_deploy_contract`, `transact_deploy_access_control_contract` and `transact_deploy_limit_control_contract`: `(hardforks, ts, db)` → `(spec, db)`.
- `transact_deploy_sequencer_registry(hardforks, ts, block_number, db, &config)` → `transact_deploy_sequencer_registry(spec, block_number, &seed, db)`, returning `SequencerRegistryError<DB::Error>` instead of `BlockExecutionError`.
- `resolve_system_address(hardforks, spec, db)` → `resolve_system_address(spec, db)`, returning `SequencerRegistryError<DB::Error>` instead of `BlockExecutionError`.
- New: `SequencerRegistrySeed { initial_sequencer, initial_admin, min_rotation_delay }`, filled from `sequencer_registry_config()` and, from Rex6, `sequencer_registry_rex6_config()`.
- `transact_deploy_sequencer_registry` rejects a seed field the spec uses and that is zero with `SequencerRegistryError::Validation`, and a missing Rex6 rotation delay with `SequencerRegistryError::MissingConfig`, in every build.
- New: `SequencerRegistryError::{Database, MissingConfig, SystemCallFailed, SystemCallReverted, Validation}`.
- Newly public: `is_apply_pending_changes_due`, `transact_apply_pending_changes`, `MegaContext::set_system_address` and `MegaEvm::set_system_address`.
- `transact_apply_pending_changes(&mut evm)` returns `SequencerRegistryError<DB::Error>`: `Database` carries the database's own error, `SystemCallFailed` any other EVM execution error, and `SystemCallReverted` a call that reverted or halted.
- The block executor does all of this itself; only code that called these system-contract helpers directly changes.
- New: `MegaEvmFactory::create_evm_with_external_envs(db, evm_env, external_envs)` builds the EVM `create_evm` builds, over external environments you supply.

### Block executor (`mega-executor`)

- `executor.evm` and `executor.receipts` (public fields) → `evm()`, `evm_mut()` and `receipts()` from `alloy_evm::block::BlockExecutor`, so import that trait.
- `executor.block_limiter` (public field) → `block_limiter()` and `block_limiter_mut()`.
- Moving `evm` and `receipts` out of an unfinished executor → `finish_partial()`, which returns both without the post-block changes.
- `execute_mega_transaction(tx)` → `run_transaction(tx)`.
- `commit_execution_outcome(outcome)` and `commit_tx_result(result)` → `commit_transaction_outcome(outcome)`.
- `BlockMegaTransactionOutcome<Tx>` → `BlockTxOutcome<Tx> { tx, tx_size, da_size, depositor, inner }`, which derefs to `MegaTransactionOutcome`; `run_transaction` and `run_transaction_with_sizes` return it.
- `MegaBlockTxResult<TxType>` → `BlockTxOutcome<TxParts<TxType>>`, with `tx_type`, `tx_hash` and `gas_limit` under `outcome.tx`.
  This is the `BlockExecutor::Result` that `execute_transaction_without_commit` returns.
- `run_tx_env_with_sizes` returns `BlockTxOutcome<TxParts<_>>` instead of `(Option<AccountInfo>, MegaTransactionOutcome)`.
- `commit_transaction_outcome` takes a `BlockTxOutcome<T>` for any `T: TxCommitMeta<Envelope>`.
  References to recovered transactions, `Recovered<T>`, `EnrichedMegaTx<T>` and `TxParts` implement `TxCommitMeta`; a custom carrier implements `into_commit_parts`.
- New: `outcome.deposit_nonce()`, the depositor's nonce before execution; `outcome.depositor` still holds the whole account.
- New: `MegaBlockExecutor::try_new(..)`, returning `Result<Self, ExecutorConfigError>`, and the factory's `try_create_executor` and `try_create_executor_with_inspector`.
- `ExecutorConfigError::{SpecMismatch, BlockGasLimitMismatch, RegolithInactive, CanyonInactive, IsthmusInactive, UnsupportedOpHardfork, BlockNumberOverflow}` are the checks `try_new` runs; the entry points add `ChainIdMismatch`.
- `MegaBlockExecutor::new` and the factory's `create_executor` and `create_executor_with_inspector` panic on the same errors (see "Behavior changes").
- New with the `test-utils` feature: `MegaBlockExecutor::new_unchecked` and the factory's `create_executor_unchecked` and `create_executor_with_inspector_unchecked`, which skip the checks.

### Block limits (`mega-executor`)

- `BlockLimits::from_hardfork_and_block_gas_limit(fork, gas)` → `BlockLimits::from_spec(spec, gas)`; pass `spec_id_at(&chain, ts)` or `hardfork_to_spec_id(fork)`.
- A `BlockLimits::no_limits().with_block_gas_limit(gas)` fallback for blocks before any MegaETH fork can become `BlockLimits::from_spec(spec_id_at(&chain, ts), gas)`, which resolves to `EQUIVALENCE` there and yields the same limits.

### Engine-neutral block core (`mega-executor`)

New; everything here except the `evm` feature bullets builds without that feature and pulls in no `revm`.

- `ChainConfig { chain_id, hardforks, base_fee_params, min_base_fee }` implements `EthereumHardforks`, `OpHardforks` and `MegaHardforks`.
- `ChainConfig` constructors and constants: `DEFAULT_MIN_BASE_FEE` (`1_000_000`), `new(chain_id, hardforks, base_fee_params)`, `with_min_base_fee(min_base_fee)`, `mainnet()`, `testnet()`, `from_chain_id(chain_id)` and, with the `genesis` feature, `from_genesis_json(json)`; `base_fee_params_at_timestamp(ts)` selects the fee parameters.
- `derive_block_env(&parent, &attrs, &chain)` derives the environment of a block built from `BlockAttributes`, returning `Result<DerivedBlockEnv, EnvDerivationError>`.
- `derive_block_env_from_header(&header, &chain)` derives the environment of an existing block, returning `Result<DerivedBlockEnv, EnvDerivationError>`.
- `derive_extra_data(&attrs, &chain)` derives the header extra data alone, returning `Result<Bytes, EnvDerivationError>`.
- `roots::{calculate_transactions_root, calculate_raw_transactions_root, calculate_receipt_root, encode_receipt_for_trie, calculate_logs_bloom}`.
- `calculate_receipt_root` and `encode_receipt_for_trie` take any `roots::TrieReceipt` (implemented for `OpReceipt` and `OpReceiptEnvelope` with the same encoding) and any `&(impl OpHardforks + ?Sized)`; `calculate_logs_bloom` takes any `TxReceipt`.
- `assemble_header(&env, &commitments, &chain)` returns `Result<Header, HeaderAssemblyError>` from `BlockCommitments { state_root, transactions_root, receipts_root, logs_bloom, gas_used, withdrawals_root }`.
- The `CommitmentEngine` trait computes a block's `CommitmentOutput { state_root, withdrawals_root }` from its state diff.
- With the `evm` feature: `ChainConfig::spec_id(ts)`, `DerivedBlockEnv::spec_id()` and `build_evm_env(&env)`, the `revm` environment at the spec of `env.active_hardfork`.
- With the `evm` feature: `ChainConfig::with_fixed_spec(spec)`, a chain that runs `spec` from genesis with the chain's params.
  Derive environments from the unforced chain and set `env.active_hardfork = fixed.hardfork(env.timestamp)` before passing them with the fixed chain, or the entry points fail with `SpecMismatch`.

### Block-level entry points (`mega-executor`, `evm` feature)

New; the block entry points run one block through `MegaBlockExecutor`, which stays the interface for anything they do not cover.

- `new_block_executor(&env, &chain, &mut state, ext_envs, limits)` and `new_block_executor_with_inspector(&env, &chain, &mut state, ext_envs, limits, inspector)` construct a stepwise `BlockExecutorFor<'a, 'c, DB, Ext, I>` directly over `&chain` and caller-owned `ExternalEnvs` (with `inspect == false` and `inspect == true` respectively), returning `Result<_, ExecutorConfigError>`.
- `build_block_on_state(&env, &chain, &mut state, retention, ext_envs, txs, &options, &mut commitment)` returns `BlockBuildOutcome { header, receipts }` or `BuildBlockError`.
- `build_block(&env, &chain, db, ext_envs, txs, &options, &mut commitment)` does the same on a fresh bundle-updating `State` over `db`, which it returns with the outcome.
- `replay_block_on_state(&env, &chain, &mut state, retention, ext_envs, txs, &options)` runs without an inspector (`inspect == false`) and returns `BlockReplayOutcome { receipts, gas_used, accessed_bucket_ids, accessed_block_hashes }` or `ReplayBlockError`.
- `replay_block(&env, &chain, db, ext_envs, txs, &options)` does the same on a fresh bundle-updating `State` over `db`, which it returns with the outcome.
- `replay_block_on_state_with_inspector(&env, &chain, &mut state, retention, ext_envs, txs, &options, inspect_from, inspector)` enables `inspector` from transaction index `inspect_from` and returns `InspectedBlockReplayOutcome { receipts, gas_used, accessed_bucket_ids, accessed_block_hashes, inspector }` or `ReplayBlockError`.
- `replay_block_with_inspector(&env, &chain, db, ext_envs, txs, &options, inspect_from, inspector)` does the same on a fresh bundle-updating `State` over `db`, which it returns with the outcome.
- `accessed_block_hashes` in both replay outcomes returns a snapshot of `State::block_hashes` after execution, so it includes any pre-populated witness block hashes as well as entries accumulated across reused `&mut State` calls unless `state.block_hashes` is cleared between blocks.
- `execute_single_tx(&env, &mut db, ext_envs, limits, tx, inspector)` runs one `MegaTransaction` under `EvmTxRuntimeLimits` in a fresh EVM without committing it, returning `SingleTxOutcome { outcome, inspector }` or `SingleTxError`.
- `retention` is a `BundleRetention` for building and an `Option<BundleRetention>` for replay, where `None` leaves the block's transitions unmerged.
- `BuildOptions { block_limits }` and `ReplayOptions { block_limits, stop_at }` are `#[non_exhaustive]`, so start from `Default` (with `with_block_limits` / `with_stop_at`).
- `block_limits: None` runs the block under `BlockLimits::from_spec` at its spec and gas limit, as the block executor does on chain.
- To trace transaction `k` as it ran in its block, use `replay_block_with_inspector` (or `replay_block_on_state_with_inspector`) with `ReplayOptions::default().with_stop_at(k + 1)` and `inspect_from = k`.
- `build_block_on_state` needs a `State` built `with_bundle_update()` that holds no changes yet, and a commitment engine with `StateDiff = BundleState`.
  A state with unmerged transitions, or with any account, contract or revert in its bundle, fails with `BuildBlockError::StateNotEmpty`.
- The inspector sees transactions only, never the pre- and post-block system calls or the nested `KeylessDeploy` sandbox; for the sandbox, drive `MegaBlockExecutor` and use `set_keyless_sandbox_hook`.
- The database and the external environments (`ExternalEnvs`) are separate handles; pass the environments of the block being executed.
- Block `txs` items are anything implementing `ExecutableTxParts<MegaTransaction, MegaTxEnvelope>`, such as `Recovered<MegaTxEnvelope>`.

### Behavior changes

These compile, but behave differently from what a v1.7.5 caller may expect.

- `MegaBlockExecutor::new` and the factory's `create_executor` and `create_executor_with_inspector` now check the spec and the block gas limit in every build.
  With `mega-evm/test-utils` enabled they used to skip these two checks, so a test that pairs a spec or limits with a block no chain builds now panics; switch it to the `*_unchecked` constructors.
- The same constructors now reject a schedule with an OP fork beyond Isthmus active at the block; they used to execute such a block by the Isthmus rules.
- They also reject a schedule in which Paris is not active at the block (`ExecutorConfigError::ParisInactive`); they used to credit the pre-merge block reward to the beneficiary.
- A database failure while applying pending `SequencerRegistry` changes is now `BlockExecutionError::Internal` carrying the database error, not a validation error.
- A database failure while loading the contract in the EIP-2935 or EIP-4788 pre-block call is now also `BlockExecutionError::Internal` carrying the database error; alloy-evm reports it as a validation error.
  In all three calls, a storage slot read that fails inside `SSTORE` is still a validation error with the failure in its message, except on specs with `EQUIVALENCE` behavior, where it is `Internal` too.
  A failed SALT bucket-capacity lookup in these calls is also still a validation error before `REX6`, which exempts them from SALT.
- A block number above `u64::MAX` is `ExecutorConfigError::BlockNumberOverflow` from the `try_*` constructors, and a validation error wrapping it from `pre_execution_changes`, instead of a panic.
  A block timestamp above `u64::MAX` is `ExecutorConfigError::TimestampOverflow` from the same constructors; it used to saturate.
- `SequencerRegistry` validation failures, and a Rex5 block without `SequencerRegistryConfig`, were `BlockValidationError::BlockHashContractCall { message }` and are now `BlockValidationError::Other(err)` wrapping the `#[non_exhaustive]` enum `mega_executor::SequencerRegistryValidationError::{MissingConfig, SystemCallFailed, SystemCallReverted, Validation}` with the same `Display` message.
  Code that matched the old variant must match `BlockValidationError::Other(err)` and call `err.downcast_ref::<mega_executor::SequencerRegistryValidationError>()` instead.
- `resolve_system_address` no longer checks that the Rex5 `SequencerRegistryConfig` params are configured.
  The block executor still fails such a block in its pre-block deploy, but a direct caller must check the params itself.
- `with_all_activated_through` keeps the per-fork params; it used to drop the params of the forks it unscheduled.
- `MegaEvm::get_accessed_bucket_ids` (and `MegaContext::accessed_bucket_ids`, `MegaBlockExecutor::get_accessed_bucket_ids`) now includes SALT bucket lookups made by nested `KeylessDeploy` sandboxes (`REX4+`), while keeping the parent's dynamic-gas multiplier cache isolated.
- `ChainConfig::from_genesis_json` is strict: among other rules, it rejects a missing `config.chainId`, a MegaETH fork scheduled without every behavior-introducing fork below it (alias forks may be skipped), a malformed recognized OP schedule or fee key, and a zero EIP-1559 elasticity or denominator.
  It returns `mega_executor::GenesisError`, whose variants name each rejection, such as `UnknownMegaHardfork` for an unknown or miscased MegaETH fork key, `UnsupportedOpHardfork` for an OP fork beyond Isthmus and `ZeroFeeParam` for a zero fee parameter.
  `crates/mega-executor/tests/fixtures/genesis/README.md` lists the rules with fixtures.
- `ChainConfig::from_chain_id` for a chain other than mainnet and testnet uses Ethereum base-fee parameters (denominator 8, elasticity 2).
- `derive_block_env` floors the base fee at `ChainConfig::min_base_fee`, which is 1,000,000 wei on every chain `ChainConfig` builds.
- `derive_block_env` returns an `EnvDerivationError` for inputs that no valid block has:
  - `TimestampNotAfterParent`: the child's timestamp is not after the parent's.
  - `GasLimitTooHigh`: the child's gas limit is above 2^63 - 1, the highest the node accepts.
  - `ParentGasUsedExceedsLimit`: the parent used more gas than its limit.
  - `MissingParentBaseFee`: the parent has no base fee.
  - `BaseFeeOverflow`: the computation of the next base fee overflows.
  - `FeeParams`: the Holocene parent's extra data does not decode, `eip1559_params` is missing from Holocene on or has exactly one zero, or the chain's own parameters have a zero where they apply.
  - `MissingParentBeaconBlockRoot` and `UnexpectedParentBeaconBlockRoot`: the root must be present from Ecotone on and absent before.
  - `UnexpectedExtraData`: `extra_data` is supplied from Holocene on.
  - `ExtraDataTooLong`: `extra_data` before Holocene is longer than 32 bytes.
  - `UnsupportedMinBaseFee`: `min_base_fee` is supplied, whatever its value.
  - `BlockNumberOverflow`: the parent has the last block number.
- `derive_block_env_from_header` returns `EnvDerivationError::MissingBaseFee` for a header without a base fee.
- MegaETH does not support OP forks beyond Isthmus, such as Jovian: at a block where one is active, every `derive_*` function returns `EnvDerivationError::UnsupportedOpHardfork`, `assemble_header` returns `HeaderAssemblyError::UnsupportedOpHardfork`, and the executor returns `ExecutorConfigError::UnsupportedOpHardfork`.
- `assemble_header` also rejects an environment of another chain (`ChainIdMismatch`), Holocene extra data that does not decode (`ExtraData`), earlier extra data longer than 32 bytes (`ExtraDataTooLong`), a gas limit above 2^63 - 1 (`GasLimitTooHigh`), gas used above the block gas limit (`GasUsedExceedsLimit`), and a parent beacon block root that is missing from Ecotone on or present before it (`MissingParentBeaconBlockRoot`, `UnexpectedParentBeaconBlockRoot`).
- Both `derive_block_env` and `derive_block_env_from_header` price blobs at the minimum from Ecotone (`excess_blob_gas` 0, `blob_gasprice` 1) and set difficulty 0.
  `mega-evme replay` keeps pricing blobs from the header's `excess_blob_gas`.
- From Isthmus the commitment engine must report the `L2ToL1MessagePasser` storage root even when the block leaves that storage untouched, by carrying the parent's; otherwise building fails with `HeaderAssemblyError::MissingWithdrawalsRoot`.
- `execute_single_tx` reads the system address from the database, which should already hold the block's pre-block changes.
  It takes no `ChainConfig`, so it cannot detect an `active_hardfork` that is not the chain's.
  It runs in a fresh EVM, so it does not reproduce the pre-`REX1` compute-gas cap that earlier transactions of a block lowered, nor the block's per-transaction admission checks.
  To observe a transaction as it ran in its block, use `replay_block_with_inspector` with `ReplayOptions::with_stop_at` and `inspect_from`.
