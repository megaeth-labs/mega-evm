//! OP EVM type family and configuration.

use crate::{L1BlockInfo, OpSpecId, OpTxEnvelope};
use alloy_primitives::U256;
use evm2::{
    Evm, EvmConfig, EvmConfigSelector, EvmTypes, EvmTypesHost, ExecutionConfig, OpcodeConfig,
    SpecId, Version, registry::HandlerError,
};

/// OP EVM instance.
pub type OpEvm<'a> = Evm<'a, OpEvmTypes>;

/// An evm2 type family that executes OP Stack transactions with this crate's handlers.
///
/// Implemented by [`OpEvmTypes`]. Downstream chains built on the OP Stack implement it for their
/// own family (own spec ids, opcode configs and extensions) and reuse
/// [`op_tx_registry`](crate::op_tx_registry), [`OpHandlerHooks`](crate::OpHandlerHooks) and
/// [`op_precompile_map`](crate::precompiles::op_precompile_map).
pub trait OpTypes: EvmTypes<Tx = OpTxEnvelope, TxResultExt = OpTxResultExt> {
    /// Returns the OP hardfork whose rules `spec` inherits.
    fn op_spec(spec: Self::SpecId) -> OpSpecId;

    /// Returns the cached L1 block info stored in the EVM extension.
    fn l1_block_info(ext: &mut Self::EvmExt) -> &mut L1BlockInfo;

    /// Returns [`estimate_tx_compressed_size`](crate::estimate_tx_compressed_size) of the running
    /// transaction's enveloped bytes, if the chain has already computed it from the same bytes.
    ///
    /// The L1 data fee is priced from it instead of compressing the bytes again. `None`, the
    /// default, makes the fee compute it when it needs it.
    fn known_tx_compressed_size(_ext: &Self::EvmExt) -> Option<u64> {
        None
    }
}

impl OpTypes for OpEvmTypes {
    fn op_spec(spec: OpSpecId) -> OpSpecId {
        spec
    }

    fn l1_block_info(ext: &mut OpEvmExt) -> &mut L1BlockInfo {
        &mut ext.l1_block_info
    }
}

/// evm2 type family for OP Stack execution.
#[derive(Clone, Copy, Debug)]
pub struct OpEvmTypes;

impl EvmTypesHost for OpEvmTypes {
    type ConfigSelector = OpConfigSelector;
    type SpecId = OpSpecId;
    type Tx = OpTxEnvelope;
    type EvmExt = OpEvmExt;
    type MessageExt = ();
    type MessageResultExt = ();
    type TxEnvExt = ();
    type TxResultExt = OpTxResultExt;
    type MessageHooks = ();
    type BlockEnvExt = OpBlockEnvExt;
    type Host<'a> = Evm<'a, Self>;
}

/// OP opcode configuration over an inherited Ethereum specification.
///
/// op-revm uses the mainnet instruction set unchanged, so this is the base opcode configuration.
#[derive(Clone, Copy, Debug)]
pub struct OpConfig<const BASE_SPEC_ID: u32>(());

impl<const BASE_SPEC_ID: u32> EvmConfig<OpEvmTypes> for OpConfig<BASE_SPEC_ID> {
    const BASE_SPEC_ID: SpecId =
        SpecId::try_from_u32(BASE_SPEC_ID).expect("invalid OP base spec id");
    const OPCODE_CONFIG: &'static OpcodeConfig<OpEvmTypes> =
        &OpcodeConfig::<OpEvmTypes>::base::<Self>();
}

/// Selects the OP opcode table for the inherited Ethereum specification of an [`OpSpecId`].
#[derive(Clone, Copy, Debug)]
pub struct OpConfigSelector;

impl EvmConfigSelector<OpEvmTypes> for OpConfigSelector {
    type Config<const BASE_SPEC_ID: u32, const CUSTOM_SPEC_ID: u32> = OpConfig<BASE_SPEC_ID>;

    fn execution_config(spec_id: OpSpecId) -> ExecutionConfig<OpEvmTypes> {
        let spec_id = SpecId::from(spec_id);
        evm2::spec_to_generic!(spec_id, |SPEC_ID| ExecutionConfig::for_config::<OpConfig<SPEC_ID>>(
        ))
    }
}

/// OP block environment extension.
///
/// OP has no extra opcode-visible block fields. L1 block info is cached per block in
/// [`OpEvmExt`] instead, mirroring op-revm's chain context.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpBlockEnvExt;

/// OP state owned by an EVM instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpEvmExt {
    /// Cached L1 block info, including the per-transaction L1 cost cache
    /// ([`L1BlockInfo::tx_l1_cost`]).
    ///
    /// Reloaded from the `L1Block` predeploy before a non-deposit transaction when
    /// [`L1BlockInfo::l2_block`] differs from the current block number. Set it with
    /// `l2_block = Some(block.number)` to inject L1 block info without a reload.
    pub l1_block_info: L1BlockInfo,
}

impl OpEvmExt {
    /// Creates the extension with injected L1 block info.
    pub const fn new(l1_block_info: L1BlockInfo) -> Self {
        Self { l1_block_info }
    }

    /// Clears the cached L1 cost of the current transaction.
    pub const fn clear_tx_l1_cost(&mut self) {
        self.l1_block_info.clear_tx_l1_cost();
    }
}

/// OP-specific transaction result fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpTxResultExt {
    /// Set when a deposit failed: it halted after Regolith, or failed validation. Only the caller
    /// nonce bump and the mint were kept. Corresponds to op-revm's `OpHaltReason::FailedDeposit`.
    pub failed_deposit: bool,
    /// Validation error that caused [`Self::failed_deposit`], if the deposit did not execute.
    pub deposit_error: Option<HandlerError>,
    /// L1 data fee credited to the `L1FeeVault`.
    pub l1_fee: U256,
    /// Operator fee credited to the `OperatorFeeVault` (on gas used, after the refund).
    pub operator_fee: U256,
}

/// Returns the evm2 [`Version`] for `spec` and `chain_id`.
///
/// OP uses mainnet gas parameters and features of the inherited Ethereum specification, like
/// alloy-op-evm's `CfgEnv::with_spec_and_mainnet_gas_params`.
pub fn op_version(spec: OpSpecId, chain_id: u64) -> Version {
    let mut version = Version::new(spec.into());
    version.chain_id = chain_id;
    version
}

/// Returns the execution config for `spec` with runtime `version` data.
pub fn op_execution_config(spec: OpSpecId, version: Version) -> ExecutionConfig<OpEvmTypes> {
    ExecutionConfig::for_spec_and_version(spec, version)
}
