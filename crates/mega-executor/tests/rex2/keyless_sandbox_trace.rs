//! The `MegaBlockExecutor` keyless-sandbox hook forwarders, driven with the `sandbox::trace`
//! tracers.

use std::{cell::RefCell, convert::Infallible, rc::Rc};

use alloy_consensus::{transaction::Recovered, Signed, TxLegacy};
use alloy_evm::{block::BlockExecutor, EvmEnv};
use alloy_op_evm::block::receipt_builder::OpAlloyReceiptBuilder;
use alloy_primitives::{Bytes, Signature, TxKind, B256, U256};
use alloy_sol_types::SolCall;
use mega_evm::{
    sandbox::trace::{paired, splice_sandbox_traces},
    test_utils::{MemoryDatabase, REVERTING_RUNTIME},
    IKeylessDeploy, MegaEvmFactory, MegaSpecId, MegaTxEnvelope, TestExternalEnvs,
    KEYLESS_DEPLOY_ADDRESS,
};
use mega_executor::{BlockLimits, MegaBlockExecutionCtx, MegaBlockExecutorFactory};
use mega_hardforks::MegaHardforkConfig;
use revm::{
    context::{BlockEnv, CfgEnv},
    database::State,
};
use revm_inspectors::tracing::{types::CallTraceNode, TracingInspector, TracingInspectorConfig};

use super::keyless_sandbox_support::{
    constructor_calls_reverter, create_pre_eip155_deploy_tx, empty_code_constructor,
    success_constructor, DEFAULT_OUTER_GAS_LIMIT, LARGE_GAS_LIMIT_OVERRIDE, LARGE_SIGNER_BALANCE,
    REVERTER, TEST_CALLER,
};

fn all_config() -> TracingInspectorConfig {
    TracingInspectorConfig::all()
}

/// Checks that arena positions, parent links, child links, and depths agree for every node.
///
/// A step carries no depth of its own: it renders one level below the frame that holds it,
/// so a grafted frame's depth is what places its steps.
fn assert_arena_consistent(nodes: &[CallTraceNode], case: &str) {
    for (idx, node) in nodes.iter().enumerate() {
        assert_eq!(node.idx, idx, "{case}: node idx must match its arena position");
        for &child in &node.children {
            assert_eq!(nodes[child].parent, Some(idx), "{case}: child {child} parent link");
            assert_eq!(
                nodes[child].trace.depth,
                node.trace.depth + 1,
                "{case}: child {child} must sit one level below {idx}"
            );
        }
        if let Some(parent) = node.parent {
            assert!(
                nodes[parent].children.contains(&idx),
                "{case}: parent {parent} must list child {idx}"
            );
        }
    }
}

fn keyless_deploy_envelope(nonce: u64, tx_bytes: Bytes) -> Recovered<MegaTxEnvelope> {
    let call_data = IKeylessDeploy::keylessDeployCall {
        keylessDeploymentTransaction: tx_bytes,
        gasLimitOverride: U256::from(LARGE_GAS_LIMIT_OVERRIDE),
    }
    .abi_encode();
    let tx = TxLegacy {
        chain_id: Some(1),
        nonce,
        gas_price: 0,
        gas_limit: DEFAULT_OUTER_GAS_LIMIT,
        to: TxKind::Call(KEYLESS_DEPLOY_ADDRESS),
        value: U256::ZERO,
        input: call_data.into(),
    };
    let signed = Signed::new_unchecked(tx, Signature::test_signature(), B256::ZERO);
    Recovered::new_unchecked(MegaTxEnvelope::Legacy(signed), TEST_CALLER)
}

/// The `MegaBlockExecutor` forwarders: attach a plain `TracingInspector`, detach, then attach
/// a `SandboxTracer`, one keyless deployment per step of a single block.
#[test]
fn test_block_executor_forwards_sandbox_hooks() {
    let (tx_a, signer_a) = create_pre_eip155_deploy_tx(success_constructor());
    let (tx_b, signer_b) = create_pre_eip155_deploy_tx(empty_code_constructor());
    let (tx_c, signer_c) = create_pre_eip155_deploy_tx(constructor_calls_reverter());
    assert_ne!(signer_a, signer_b);
    assert_ne!(signer_b, signer_c);

    let mut db = MemoryDatabase::default();
    for signer in [signer_a, signer_b, signer_c] {
        db.set_account_balance(signer, U256::from(LARGE_SIGNER_BALANCE));
    }
    db.set_account_code(REVERTER, Bytes::from_static(&REVERTING_RUNTIME));
    let mut state = State::builder().with_database(&mut db).build();

    let evm_factory =
        MegaEvmFactory::new().with_external_env_factory(TestExternalEnvs::<Infallible>::new());
    let hardforks = MegaHardforkConfig::default().with_all_activated();
    let factory =
        MegaBlockExecutorFactory::new(&hardforks, evm_factory, OpAlloyReceiptBuilder::default());

    let mut cfg_env = CfgEnv::default();
    cfg_env.spec = MegaSpecId::REX5;
    let block_env = BlockEnv { gas_limit: 4 * DEFAULT_OUTER_GAS_LIMIT, ..Default::default() };
    let evm_env = EvmEnv::new(cfg_env, block_env);
    let block_ctx =
        MegaBlockExecutionCtx::new(B256::ZERO, None, Bytes::new(), BlockLimits::no_limits());

    let (outer, sandbox) = paired(all_config());
    let mut executor = factory.create_executor_with_inspector_unchecked(
        &mut state,
        block_ctx,
        evm_env,
        outer.clone(),
    );
    // `apply_pre_execution_changes` needs a configured SequencerRegistry on REX5+, and
    // KeylessDeploy interception does not depend on the predeploy bytecode.
    executor.evm_mut().ctx.modify_chain(|chain| {
        chain.operator_fee_scalar = Some(U256::ZERO);
        chain.operator_fee_constant = Some(U256::ZERO);
    });

    // A plain tracing inspector records the sandbox CREATE on its own.
    let direct = Rc::new(RefCell::new(TracingInspector::new(all_config())));
    executor.set_keyless_sandbox_hook(Rc::clone(&direct));
    outer.fuse();
    executor
        .execute_transaction_with_result_closure(&keyless_deploy_envelope(0, tx_a), |result| {
            assert!(result.inner.result.is_success(), "tx A: {:?}", result.inner.result);
        })
        .expect("tx A executes");
    {
        let direct_ref = direct.borrow();
        let nodes = direct_ref.traces().nodes();
        assert!(nodes[0].trace.kind.is_any_create(), "tx A: the sandbox CREATE is its root");
        assert_eq!(nodes[0].trace.address, signer_a.create(0));
        assert!(nodes[0].trace.success);
    }
    direct.borrow_mut().fuse();

    // Detached: the sandbox still runs and nothing records it.
    executor.clear_keyless_sandbox_hook();
    outer.fuse();
    executor
        .execute_transaction_with_result_closure(&keyless_deploy_envelope(1, tx_b), |result| {
            assert!(result.inner.result.is_success(), "tx B: {:?}", result.inner.result);
        })
        .expect("tx B executes");
    assert!(direct.borrow().traces().nodes()[0].trace.status.is_none(), "tx B: nothing recorded");
    assert_eq!(sandbox.borrow().pending(), 0, "tx B: nothing recorded");

    // The sandbox tracer records, and the splice grafts the constructor's reverted CALL under
    // the CREATE.
    executor.set_keyless_sandbox_hook(Rc::clone(&sandbox));
    outer.fuse();
    executor
        .execute_transaction_with_result_closure(&keyless_deploy_envelope(2, tx_c), |result| {
            assert!(result.inner.result.is_success(), "tx C: {:?}", result.inner.result);
        })
        .expect("tx C executes");
    assert_eq!(sandbox.borrow().pending(), 1, "tx C: sandbox recorded");
    splice_sandbox_traces(&mut outer.borrow_mut(), &mut sandbox.borrow_mut());
    {
        let outer_ref = outer.borrow();
        let nodes = outer_ref.traces().nodes();
        assert_arena_consistent(nodes, "tx C");
        assert_eq!(nodes[0].trace.address, KEYLESS_DEPLOY_ADDRESS);
        assert_eq!(nodes[0].children.len(), 1, "tx C: one grafted CREATE");
        let create = &nodes[nodes[0].children[0]];
        assert_eq!(create.trace.address, signer_c.create(0));
        assert_eq!(create.children.len(), 1, "tx C: the constructor's CALL");
        let call = &nodes[create.children[0]];
        assert_eq!(call.trace.address, REVERTER);
        assert!(!call.trace.success, "tx C: the reverter call reverts");
        assert_eq!(call.trace.depth, 2);
    }
}
