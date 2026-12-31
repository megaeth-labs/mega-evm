//! OP EVM factory.

use crate::{
    OpEvm, OpEvmExt, OpEvmTypes, OpPrecompiles, OpSpecId, op_execution_config, op_tx_registry,
    op_version,
};
use evm2::{
    Evm, ExecutionConfig, TxResult, Version, env::BlockEnv, evm::DynDatabase, registry::TxRegistry,
};

/// OP EVM factory.
///
/// Inherent methods mirror reth's evm2 `EvmFactory` trait without depending on reth.
#[derive(Clone, Debug, Default)]
pub struct OpEvmFactory;

impl OpEvmFactory {
    /// Returns the evm2 [`Version`] for `spec` and `chain_id`.
    pub fn version(&self, spec: OpSpecId, chain_id: u64) -> Version {
        op_version(spec, chain_id)
    }

    /// Returns the execution config for `spec` with runtime `version` data.
    pub fn execution_config(
        &self,
        spec: OpSpecId,
        version: Version,
    ) -> ExecutionConfig<OpEvmTypes> {
        op_execution_config(spec, version)
    }

    /// Returns the transaction registry for `spec`.
    pub fn tx_registry(&self, spec: OpSpecId) -> TxRegistry<OpEvmTypes, TxResult<OpEvmTypes>> {
        op_tx_registry(spec)
    }

    /// Returns the precompiles for `spec`.
    pub fn precompiles(&self, spec: OpSpecId) -> OpPrecompiles {
        OpPrecompiles::new(spec)
    }

    /// Installs the OP precompiles for the EVM's active spec.
    pub fn configure_evm(&self, evm: &mut OpEvm<'_>) {
        let spec = evm.config_spec_id();
        evm.set_precompiles(self.precompiles(spec));
    }

    /// Creates a configured OP EVM.
    pub fn create_evm<'a>(
        &self,
        spec: OpSpecId,
        version: Version,
        block: BlockEnv<OpEvmTypes>,
        db: impl DynDatabase + 'a,
    ) -> OpEvm<'a> {
        Evm::new_with_execution_config_and_ext(
            self.execution_config(spec, version),
            spec,
            block,
            self.tx_registry(spec),
            db,
            self.precompiles(spec),
            OpEvmExt::default(),
        )
    }
}
