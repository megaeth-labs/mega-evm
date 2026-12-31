//! The engine's constructor: a factory over a validated [`ChainConfig`] that makes every EVM the
//! engine runs, a block session ([`SatinFactory::start_block`]) or a single transaction's EVM
//! ([`SatinFactory::evm`]).
//!
//! The factory installs what the spec fixes, whatever a caller supplies (`SATIN-ACT-009`): Satin's
//! version (its gas schedule, state and history byte prices, EIP-8037/2780/7708, the execution
//! cap, the code and initcode limits, the chain-id check), the chain id of the configuration,
//! Satin's transaction limits and detention caps, the transaction registry and the precompile
//! set. A block's activation facts — whether Satin activates in it, whether it admits only
//! deposits, whether it is block zero — are worked out from the configuration and the parent
//! context ([`ChainConfig::activation`]), never taken from the caller (`SATIN-ACT-010`).
//!
//! Every EVM reads SALT's bucket capacities from a snapshot the caller gives it
//! ([`SaltSnapshot`]); there is no default that answers a bucket the snapshot cannot read. A block
//! session's snapshot must be of the block's parent ([`SnapshotId::parent_hash`]): the same height
//! under another parent is another snapshot.
//!
//! Every EVM is connected to the oracle service and the Oracle observer its caller gives it
//! ([`OracleServices`], `BlockServices::oracle` for a block session, an argument of
//! [`SatinFactory::evm`] and [`SatinFactory::simulated_evm`] for a single transaction), each
//! optional: without a service every Oracle read pushes the slot's value on the chain, as a node
//! that validates or replays a block reads it.
//!
//! Simulations — a tool's or a test's counterfactual run — use the separately named entry points
//! ([`SatinFactory::start_simulated_block`], [`SatinFactory::simulated_evm`]) with the switches of
//! a [`Simulation`]; a session reports whether it is one ([`BlockSession::is_simulation`]). The
//! consensus entry points take no switch.

use crate::{
    MegaSpec, MegaTypes, SEQUENCER_REGISTRY, TxLimits,
    block::BlockSession,
    chain::{Activation, ChainConfig, Engine, Fork, ProtocolParams},
    error::{BlockError, BlockIdentity, ErrorContext, InputError, Phase},
    oracle::{OracleServices, OracleState},
    salt::{SaltCache, SaltSnapshot},
    system_contracts::RegistryRead,
};
use alloc::{boxed::Box, sync::Arc};
use alloy_primitives::{Address, B256, U256};
use evm2::{
    Evm, EvmFeatures, ExecutionConfig, Inspector, Version,
    bytecode::Bytecode,
    env::BlockEnv,
    evm::{AccountInfo, DbResult, DynDatabase},
    interpreter::Word,
};

/// The header fields of a block the engine reads, from the consumer's authenticated header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlockHeader {
    pub number: u64,
    pub timestamp: u64,
    pub beneficiary: Address,
    pub gas_limit: u64,
    pub base_fee: u64,
    pub difficulty: U256,
    /// The header's mix hash, the block's `PREVRANDAO`.
    pub prevrandao: B256,
    /// Zero on every OP chain header; the engine executes no other.
    pub excess_blob_gas: u64,
    pub parent_hash: B256,
    pub parent_beacon_block_root: Option<B256>,
}

/// What precedes the block: nothing for block zero, otherwise its authenticated parent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParentContext {
    /// The block is block zero, which has no parent.
    BlockZero,
    /// The block's parent, from the consumer's authenticated chain.
    Parent { number: u64, hash: B256, timestamp: u64 },
}

/// A block to execute: its header and what precedes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockInput {
    pub header: BlockHeader,
    pub parent: ParentContext,
}

/// What the node supplies a block beside its state.
pub struct BlockServices<'a> {
    /// SALT's bucket capacities in the block's parent state, the state the database reads: the
    /// factory refuses a snapshot of another parent. Shared, so a node can hand the same snapshot
    /// to several sessions of a block; a node that runs them on several threads keeps its own
    /// thread-safe snapshot in an `Arc` and gives each session a clone of it.
    pub salt: Arc<dyn SaltSnapshot>,
    /// The oracle service the block's Oracle reads ask and its hints are handed to, and the
    /// observer of each transaction's and pre-block system call's Oracle accesses; neither by
    /// default (a validator's or a replaying node's block).
    pub oracle: OracleServices,
    /// An inspector that observes the whole block, its pre-block calls included. It observes; it
    /// does not change what the block executes.
    pub inspector: Option<Box<dyn Inspector<MegaTypes> + 'a>>,
}

impl BlockServices<'_> {
    /// The services of a block over the SALT snapshot `salt`, with no oracle service, no Oracle
    /// observer and no inspector.
    pub fn new(salt: Arc<dyn SaltSnapshot>) -> Self {
        Self { salt, oracle: OracleServices::default(), inspector: None }
    }
}

/// The explicitly named switches of a simulation: a run that is not the chain's, which a tool or a
/// test asks for by name. Each defaults to off, the consensus rule; they are independent, and any
/// of them, or none, makes the run a simulation. They hold for a single transaction's EVM and for a
/// block session alike.
///
/// An RPC node's `eth_call` turns on all but [`Self::skip_nonce_check`] (it fills the nonce in),
/// [`Self::limits`] and, when it has no limit of its own, [`Self::memory_limit`]; its gas estimate
/// leaves the block gas limit and the execution cap in force, as the estimate is of a transaction
/// for a block.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Simulation {
    /// Transactions run without their sender's nonce check.
    pub skip_nonce_check: bool,
    /// Transactions run without EIP-3607's refusal of a sender with code.
    pub skip_eip3607: bool,
    /// Transactions run whatever they offer against the block's base fee. A price below the base
    /// fee still credits the base fee vault with the whole base fee, as in op-revm: a run that
    /// must create no ether also sets [`Self::skip_fee_charge`].
    pub skip_base_fee_check: bool,
    /// Nobody pays a fee and nobody is credited one: no gas, L1 data or operator fee, no refund,
    /// no beneficiary reward, no vault credit. The fee computation does not run, so it does
    /// not read the L1 block contract; a block session still reads its footprint scalar, which
    /// is no fee. The transaction must still carry its enveloped bytes, which may be empty.
    pub skip_fee_charge: bool,
    /// Transactions run without the check that their sender can pay their value and fees. The
    /// sender is given what it lacks, unless [`Self::skip_balance_top_up`] is set too.
    pub skip_balance_check: bool,
    /// A sender the skipped balance check let through keeps its own balance, so a value it cannot
    /// fund fails when it is transferred. No effect while the balance check is on. With
    /// fees still charged it pays what it has and every credit is whole.
    pub skip_balance_top_up: bool,
    /// Nothing is held to the block's gas limit: a transaction's gas limit, and in a block session
    /// the gas and the data-availability footprint of the block so far
    /// ([`BlockLimiter::block_gas_limit`](crate::block::BlockLimiter::block_gas_limit) is then
    /// `u64::MAX`). The `GASLIMIT` opcode still answers the block's.
    pub skip_block_gas_limit: bool,
    /// The whole gas limit is regular gas: the execution cap
    /// ([`EXECUTION_CAP`](crate::ledger::EXECUTION_CAP)) splits off no reservoir and bounds no
    /// intrinsic gas. Satin has no other cap on a transaction's gas limit.
    pub skip_execution_cap: bool,
    /// The memory a call frame may hold, in bytes, instead of Satin's
    /// ([`FRAME_MEMORY_LIMIT`](crate::ledger::FRAME_MEMORY_LIMIT)), which only the gas an
    /// execution cap allows keeps out of reach. A larger one than Satin's is Satin's. It holds
    /// for a block session's pre-block calls too.
    pub memory_limit: Option<u64>,
    /// Per-transaction limits and detention caps other than Satin's.
    pub limits: Option<TxLimits>,
    /// Comparison only: the rules of the implementation under review to run under
    /// (`Lite::reference_rules`), the version [`crate::satin_version_under`] builds.
    #[cfg(feature = "compare")]
    pub reference_rules: Vec<crate::ReferenceRule>,
}

/// Installs the switches of `simulation` that are the EVM version's.
fn install_switches(simulation: &Simulation, version: &mut Version) {
    for (skip, check) in [
        (simulation.skip_nonce_check, EvmFeatures::NONCE_CHECK),
        (simulation.skip_eip3607, EvmFeatures::EIP3607),
        (simulation.skip_base_fee_check, EvmFeatures::BASE_FEE_CHECK),
        (simulation.skip_fee_charge, EvmFeatures::FEE_CHARGE),
        (simulation.skip_balance_check, EvmFeatures::BALANCE_CHECK),
        (simulation.skip_balance_top_up, EvmFeatures::BALANCE_TOP_UP),
        (simulation.skip_block_gas_limit, EvmFeatures::BLOCK_GAS_LIMIT_CHECK),
    ] {
        if skip {
            version.features.remove(check);
        }
    }
    if simulation.skip_execution_cap {
        version.tx_gas_limit_cap = u64::MAX;
    }
    if let Some(limit) = simulation.memory_limit {
        version.memory_limit = limit;
    }
}

/// The engine's factory over one validated chain configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SatinFactory {
    config: ChainConfig,
}

impl SatinFactory {
    pub const fn new(config: ChainConfig) -> Self {
        Self { config }
    }

    pub const fn config(&self) -> &ChainConfig {
        &self.config
    }

    /// The protocol values every Satin block of the chain executes on (`SATIN-ACT-009`).
    pub fn protocol(&self) -> ProtocolParams {
        self.config.protocol()
    }

    /// Starts the block `input` over `database` under consensus rules: checks the input against
    /// the configuration and its parent, and the SALT snapshot against the parent, derives its
    /// activation facts, and runs its pre-block sequence. The session returned is ready for
    /// transactions.
    pub fn start_block<'a>(
        &self,
        input: &BlockInput,
        database: impl DynDatabase + 'a,
        services: BlockServices<'a>,
    ) -> Result<BlockSession<'a>, BlockError> {
        self.start(input, database, services, None)
    }

    /// [`Self::start_block`] under a simulation's switches.
    pub fn start_simulated_block<'a>(
        &self,
        input: &BlockInput,
        database: impl DynDatabase + 'a,
        services: BlockServices<'a>,
        simulation: &Simulation,
    ) -> Result<BlockSession<'a>, BlockError> {
        self.start(input, database, services, Some(simulation))
    }

    fn start<'a>(
        &self,
        input: &BlockInput,
        database: impl DynDatabase + 'a,
        services: BlockServices<'a>,
        simulation: Option<&Simulation>,
    ) -> Result<BlockSession<'a>, BlockError> {
        let activation = self.check_input(input)?;
        let h = &input.header;
        let snapshot = services.salt.id();
        if snapshot.parent_hash != h.parent_hash {
            return Err(BlockError::input(InputError::SaltSnapshotParent {
                parent_hash: h.parent_hash,
                snapshot,
            }));
        }
        let block = BlockEnv::<MegaTypes> {
            number: U256::from(h.number),
            beneficiary: h.beneficiary,
            timestamp: U256::from(h.timestamp),
            gas_limit: U256::from(h.gas_limit),
            basefee: U256::from(h.base_fee),
            difficulty: h.difficulty,
            prevrandao: U256::from_be_bytes(h.prevrandao.0),
            // An OP header has no excess blob gas ([`Self::check_input`]): the minimum.
            blob_basefee: U256::from(1),
            slot_num: U256::ZERO,
            ..BlockEnv::<MegaTypes>::default()
        };
        let mut evm = self.build(block, database, services.salt, services.oracle, simulation);
        if let Some(inspector) = services.inspector {
            evm.set_boxed_inspector(inspector);
            // The inspector observes the whole block, its pre-block calls included.
            evm.set_inspect_system_calls(true);
        }
        let identity = BlockIdentity { number: h.number, parent_hash: h.parent_hash };
        let limits = simulation.and_then(|s| s.limits).unwrap_or(TxLimits::SATIN);
        // A configuration that schedules Satin carries its bootstrap values (`SATIN-REG-009`), and
        // the block's timestamp is a Satin one ([`Self::check_input`]).
        let bootstrap =
            self.config.registry_bootstrap().ok_or(BlockError::input(InputError::NotSatin {
                timestamp: h.timestamp,
                warren_time: None,
            }))?;
        BlockSession::start(
            evm,
            identity,
            snapshot,
            h.parent_beacon_block_root,
            activation,
            bootstrap,
            limits,
            simulation.is_some(),
        )
    }

    /// A single transaction's EVM in the block environment `block`, under Satin's rules: for a
    /// transaction executed outside a block session (a call, an estimate). It reads SALT from
    /// `salt`, which the caller binds to the state `database` reads (the environment carries no
    /// parent to check it against), and is connected to `oracle`'s service and observer, when it
    /// names them (`OracleServices::default()`: neither, every Oracle read pushing the slot's
    /// value). Its live system address is resolved once, now, off the state it runs on, as a block
    /// resolves its own ([`Self::resolve_system_address`]), so a transaction is priced as in a
    /// block: none reads the registry for its classification. A caller that knows the block's
    /// resolved address may set `Lite::system_address` instead. A connected service is also handed
    /// every hint the transaction admits, which an RPC call or an estimate pays nothing for: an RPC
    /// caller that wants the service's answers without its hints wraps the service in an adapter
    /// that keeps [`OracleService::hint`](crate::oracle::OracleService::hint)'s default.
    pub fn evm<'a>(
        &self,
        block: BlockEnv<MegaTypes>,
        database: impl DynDatabase + 'a,
        salt: Arc<dyn SaltSnapshot>,
        oracle: OracleServices,
    ) -> Result<Evm<'a, MegaTypes>, BlockError> {
        let timestamp = u64::try_from(block.timestamp)
            .map_err(|_| BlockError::input(InputError::TimestampTooLarge))?;
        self.check_timestamp(timestamp)?;
        let mut evm = self.build(block, database, salt, oracle, None);
        Self::resolve_system_address(&mut evm)?;
        Ok(evm)
    }

    /// [`Self::evm`] under a simulation's switches.
    pub fn simulated_evm<'a>(
        &self,
        block: BlockEnv<MegaTypes>,
        database: impl DynDatabase + 'a,
        salt: Arc<dyn SaltSnapshot>,
        oracle: OracleServices,
        simulation: &Simulation,
    ) -> Result<Evm<'a, MegaTypes>, BlockError> {
        let timestamp = u64::try_from(block.timestamp)
            .map_err(|_| BlockError::input(InputError::TimestampTooLarge))?;
        self.check_timestamp(timestamp)?;
        let mut evm = self.build(block, database, salt, oracle, Some(simulation));
        Self::resolve_system_address(&mut evm)?;
        Ok(evm)
    }

    /// A single transaction's EVM's live system address (`SATIN-REG-002`): the registry's account
    /// and slot 0 read directly off the state, neither loaded into a transaction, warmed nor
    /// charged. Outside a block nothing is invalidated: a registry that is absent, holds other code
    /// or names no address leaves no address the system address. A read the database cannot serve
    /// is an internal error.
    fn resolve_system_address(evm: &mut Evm<'_, MegaTypes>) -> Result<(), BlockError> {
        if crate::off("registry_read") {
            return Ok(());
        }
        let read = RegistryRead::read(evm).map_err(|(slot, e)| {
            let context = ErrorContext { slot, ..ErrorContext::account(SEQUENCER_REGISTRY) };
            BlockError::read(Phase::SystemAddressResolution, e, context)
        })?;
        evm.ext_mut().system_address = read.resolve().ok();
        Ok(())
    }

    /// A Satin timestamp, at which no fork the engine has no rules for is active.
    fn check_timestamp(&self, timestamp: u64) -> Result<(), BlockError> {
        if self.config.engine_at(timestamp) != Engine::Satin {
            return Err(BlockError::input(InputError::NotSatin {
                timestamp,
                warren_time: self.config.warren_time(),
            }));
        }
        if let Some(fork) = Fork::UNSUPPORTED_UNDER_SATIN
            .into_iter()
            .find(|fork| self.config.is_active(*fork, timestamp))
        {
            return Err(BlockError::input(InputError::UnsupportedFork { fork, timestamp }));
        }
        Ok(())
    }

    /// The block's input against the configuration and its parent, and its activation facts.
    fn check_input(&self, input: &BlockInput) -> Result<Activation, BlockError> {
        let h = &input.header;
        let genesis_timestamp = self.config.genesis_timestamp();
        self.check_timestamp(h.timestamp)?;
        let fail = |e| Err(BlockError::input(e));
        let parent_timestamp = match input.parent {
            ParentContext::BlockZero => {
                if h.number != 0 {
                    return fail(InputError::Number { number: h.number, parent: None });
                }
                if h.timestamp != genesis_timestamp {
                    return fail(InputError::GenesisTimestamp {
                        timestamp: h.timestamp,
                        genesis_timestamp,
                    });
                }
                None
            }
            ParentContext::Parent { number, hash, timestamp } => {
                if number.checked_add(1) != Some(h.number) {
                    return fail(InputError::Number { number: h.number, parent: Some(number) });
                }
                if h.parent_hash != hash {
                    return fail(InputError::ParentHash {
                        parent_hash: h.parent_hash,
                        parent: hash,
                    });
                }
                if timestamp > h.timestamp {
                    return fail(InputError::ParentAfterBlock {
                        parent_timestamp: timestamp,
                        timestamp: h.timestamp,
                    });
                }
                if timestamp < genesis_timestamp || number == 0 && timestamp != genesis_timestamp {
                    return fail(InputError::GenesisTimestamp { timestamp, genesis_timestamp });
                }
                Some(timestamp)
            }
        };
        if h.excess_blob_gas != 0 {
            return fail(InputError::ExcessBlobGas { excess_blob_gas: h.excess_blob_gas });
        }
        Ok(self.config.activation(h.timestamp, parent_timestamp))
    }

    /// An EVM with what the spec fixes installed, reading SALT from `salt`, connected to
    /// `oracle`, plus a simulation's switches.
    fn build<'a>(
        &self,
        block: BlockEnv<MegaTypes>,
        database: impl DynDatabase + 'a,
        salt: Arc<dyn SaltSnapshot>,
        oracle: OracleServices,
        simulation: Option<&Simulation>,
    ) -> Evm<'a, MegaTypes> {
        #[cfg(feature = "compare")]
        let mut version = crate::satin_version_under(
            simulation.map(|s| s.reference_rules.as_slice()).unwrap_or_default(),
        );
        #[cfg(not(feature = "compare"))]
        let mut version = crate::satin_version();
        version.chain_id = self.config.chain_id();
        if let Some(s) = simulation {
            install_switches(s, &mut version);
        }
        let config = ExecutionConfig::<MegaTypes>::for_spec_and_version(MegaSpec::Satin, version);
        let mut evm = Evm::<MegaTypes>::new_with_execution_config(
            config,
            MegaSpec::Satin,
            block,
            crate::tx::registry(),
            ReadsAbsentStorage(database),
            crate::precompiles(),
        );
        let ext = evm.ext_mut();
        ext.salt = SaltCache::new(salt);
        ext.oracle = OracleState::new(oracle);
        ext.limits = simulation.and_then(|s| s.limits).unwrap_or(TxLimits::SATIN);
        #[cfg(feature = "compare")]
        if let Some(s) = simulation {
            ext.reference_rules = s.reference_rules.clone();
        }
        evm
    }
}

/// The engine's database: the caller's, which tells evm2 that it holds storage for accounts it
/// reports as absent. evm2 then reads an uncached slot of such an account from the database, as
/// revm does, instead of answering zero without a read, so the read set holds that read (the values
/// are the same for a consistent database). The negative control `absent_storage_read` turns it
/// off.
struct ReadsAbsentStorage<D>(D);

impl<D: DynDatabase> DynDatabase for ReadsAbsentStorage<D> {
    fn get_account(&mut self, address: &Address) -> DbResult<Option<AccountInfo>> {
        self.0.get_account(address)
    }

    fn get_code_by_hash(&mut self, code_hash: &B256) -> DbResult<Bytecode> {
        self.0.get_code_by_hash(code_hash)
    }

    fn get_storage(&mut self, address: &Address, key: &Word) -> DbResult<Word> {
        self.0.get_storage(address, key)
    }

    fn get_block_hash(&mut self, number: &Word) -> DbResult<B256> {
        self.0.get_block_hash(number)
    }

    fn has_storage_for_absent_accounts(&self) -> bool {
        !crate::off("absent_storage_read")
    }
}
