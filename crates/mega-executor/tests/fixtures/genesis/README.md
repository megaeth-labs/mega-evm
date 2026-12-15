# Genesis fixtures

Pass each JSON file directly to `ChainConfig::from_genesis_json`.
Names in the tables omit `.json`.
Accepted schedules preserve the specified activation times and bootstrap values.
Omitted or null MegaETH timestamps leave the fork unscheduled.

Upstream citations name a crate at the version `Cargo.lock` pins, a tagged reth release, or a path in the Optimism monorepo (`https://github.com/ethereum-optimism/optimism`) at `f67d87cd5c9992b62d215c043917b94e3f019629`, the revision `Cargo.lock` pins.
Every rejection returns the typed `GenesisError` variant named in the last column.
The schedule checks run after the bootstrap fields are decoded, so a schedule that is both out of order and missing a scheduled fork's bootstrap reports the bootstrap error.

| Rule | Reason | Fixture and expected result |
| --- | --- | --- |
| 1. Reject a malformed MegaETH timestamp | A fork time is an unsigned integer. Reading a malformed value as unscheduled would run later blocks on an earlier spec without an error. | `rex5-time-malformed`, `rex6-time-malformed` → `Json`. `rex5-time-null` → accept, no MegaETH forks. |
| 2. Reject an unknown or miscased MegaETH fork-time key | A misspelled fork key would otherwise be ignored and leave that fork unscheduled. Every key that matches `miniRex<digits>Time` or `rex<digits>Time`, ignoring case, must be a known fork key spelled exactly. | `unknown-rex-time`, `unknown-mini-rex-time`, `miscased-rex6-suffix`, `miscased-rex6-prefix`, `miscased-mini-rex-time` → `UnknownMegaHardfork` with the exact input key. |
| 3. Reject decreasing timestamps even across omitted forks | Forks activate in ladder order, so activation times must not decrease, including across forks left unscheduled in between. | `decreasing-adjacent` → `Schedule(UnorderedForks)` (Rex 10, Rex1 5). `decreasing-across-gap` → `Schedule(UnorderedForks)` (MiniRex 10, Rex 5). `rex6-before-rex5` → `Schedule(UnorderedForks)` (Rex5 10, Rex6 5). `equal-timestamps` and `rex5-rex6-equal-timestamps` → accept. |
| 4. Require Rex5 when Rex6 is scheduled | Rex6 builds on the SequencerRegistry that Rex5 introduces, and Rex5 is a behavior-introducing rung below Rex6. | `rex6-without-rex5` → `Schedule(SkippedRung)` (missing Rex5, scheduled Rex6). |
| 5. Reject supported-by-OP fork keys beyond Isthmus when scheduled | MegaETH runs on the Isthmus OP base layer, so a genesis that schedules a later OP fork describes a chain this executor cannot run. The checked keys are the post-Isthmus keys OP's genesis loader reads (`rust/op-reth/crates/chainspec/src/lib.rs:385–396`). | `jovian-time`, `karst-time`, `lagoon-time` → `UnsupportedOpHardfork` with the corresponding fork name. |
| 6. Require the Rex5 sequencer field when Rex5 is scheduled | Rex5 seeds the SequencerRegistry with an initial sequencer, so a schedule that activates Rex5 must supply it. | `rex5-bootstrap-absent`, `rex5-bootstrap-admin-only` → `MissingBootstrap` for Rex5. |
| 7. Require the Rex5 admin field when Rex5 is scheduled | Rex5 seeds the SequencerRegistry with an initial admin, so a schedule that activates Rex5 must supply it. | `rex5-bootstrap-sequencer-only` → `MissingBootstrap` for Rex5. |
| 8. Parse the Rex5 sequencer as an address | A malformed sequencer cannot seed the registry, so it is reported like a missing one. | `rex5-bootstrap-malformed-sequencer` → `MissingBootstrap` for Rex5. |
| 9. Parse the Rex5 admin as an address | A malformed admin cannot seed the registry, so it is reported like a missing one. | `rex5-bootstrap-malformed-admin` → `MissingBootstrap` for Rex5. |
| 10. Reject a zero Rex5 sequencer | The zero address cannot hold the sequencer role, so `SequencerRegistryConfig::new` rejects it. | `rex5-bootstrap-zero-sequencer` → `InvalidParams` for Rex5, sequencer. |
| 11. Reject a zero Rex5 admin | The zero address cannot hold the admin role, so `SequencerRegistryConfig::new` rejects it. | `rex5-bootstrap-zero-admin` → `InvalidParams` for Rex5, admin. |
| 12. Require the Rex6 delay when Rex6 is scheduled | Rex6 seeds the registry's minimum rotation delay, and the contract has no setter for it, so a schedule that activates Rex6 must supply it. | `rex6-bootstrap-absent` → `MissingBootstrap` for Rex6. |
| 13. Parse the Rex6 delay as an unsigned integer | A malformed delay cannot seed the registry, so it is reported like a missing one. | `rex6-bootstrap-malformed` → `MissingBootstrap` for Rex6. |
| 14. Reject a zero Rex6 delay | A zero delay disables the reaction window the delay exists to guarantee, so `SequencerRegistryRex6Config` takes a `NonZeroU64`. | `rex6-bootstrap-zero` → `InvalidParams` for Rex6. |
| 15. Require `config.chainId` | Alloy's `Genesis` defaults a missing chain ID to 1 (`alloy-genesis@2.0.5`, `src/lib.rs:312–317,1072–1077`), so a file without one would load with Ethereum mainnet's chain ID. | `missing-chain-id` → `MissingChainId`. |
| 16. Require the prior behavior-introducing rungs | A schedule must climb the spec ladder without gaps, so a fork scheduled without every behavior-introducing fork below it is rejected. The alias forks MiniRex1 and MiniRex2 re-execute an earlier spec, so leaving them unscheduled skips no behavior. `MegaHardforks::validate_schedule` enforces this. | `skipped-behavior-fork` → `Schedule(SkippedRung)` (missing Rex, scheduled Rex1). `alias-without-base` → `Schedule(SkippedRung)` (missing MiniRex, scheduled MiniRex1). `alias-only-gap` → accept, MiniRex1/2 remain unscheduled. |
| 17. Ignore bootstrap fields for unscheduled forks | A fork's params are read only when that fork is scheduled, so the fields of an unscheduled fork are not validated and its params stay unset. | `unscheduled-bootstrap-ignored` and `rex6-unscheduled-bootstrap-ignored` → accept, omit params for the unscheduled forks. |
| 18. Reject a zero `eip1559Elasticity`, `eip1559Denominator` or `eip1559DenominatorCanyon` | The next base fee divides by these parameters, and the Alloy helper returns the parent's base fee unchanged when one is zero. This rule is stricter than mega-reth, whose loader accepts a zero. | `optimism-zero-elasticity`, `optimism-zero-denominator`, `optimism-zero-canyon-denominator` → `ZeroFeeParam` with the corresponding key. |

The standalone `skipped-behavior-fork` and `alias-without-base` files isolate rule 16 from the other schedule checks.

The executor also rejects malformed values for the OP schedule and fee keys it reads, because a typo there would otherwise change the fork schedule or the fee parameters without an error.
In particular, `regolithTime: "abc"` and a nonnumeric `bedrockBlock` such as `"0x0"` return `Json`, whereas OP's loader drops the OP fork settings after a decode error.
`test_malformed_op_fork_settings_reject_the_genesis` checks both with inline JSON.
Malformed `optimism` fields also return `Json` here, while OP's loader falls back to Ethereum fee parameters when fee decoding fails.
OP's decoding paths are `rust/op-alloy/crates/rpc-types/src/genesis.rs:24–31,39–42,98–106`.

Paris uses zero terminal total difficulty and retains any `mergeNetsplitBlock`.
Only `eip155Block` schedules Spurious Dragon.
Shanghai, Cancun, and Prague are derived from Canyon, Ecotone, and Isthmus.
The parser ignores `terminalTotalDifficulty`, `eip158Block`, `daoForkBlock`, `shanghaiTime`, `cancunTime`, and `pragueTime` regardless of their types.
The mapping follows OP's `From<Genesis> for OpChainSpec` (`rust/op-reth/crates/chainspec/src/lib.rs:346–414`).

| Accepted fixture or output | Expected result and provenance |
| --- | --- |
| `empty-schedule`, `unrelated-config-key` | No MegaETH forks or bootstrap params. A key that is not a MegaETH fork time, such as `someUnrelated`, is ignored. |
| `complete-mega-schedule` | Every input activation and both sets of params. |
| `mixed-op-and-mega-forks` | Cancun at 1, Granite at 2, Holocene and MiniRex at 3, and Isthmus and Prague at 6, following the OP mapping above. The constant fee params use denominator 50 and elasticity 6, from the explicit `optimism` fields, as OP's `OpGenesisInfo::extract_from` reads them (`rust/op-reth/crates/chainspec/src/lib.rs:470–478`). |
| `optimism-canyon-fee-params` | Elasticity 6, London denominator 50, Canyon denominator 250, with Canyon active from timestamp 10, as `OpGenesisInfo::extract_from` builds them (`rust/op-reth/crates/chainspec/src/lib.rs:470–495`). |
| Omitted or incomplete `optimism` fee config | Ethereum parameters (denominator 8 and elasticity 2), `BaseFeeParams::ethereum()` in `alloy-eips@2.0.5`. OP's loader keeps its default in this case (`rust/op-reth/crates/chainspec/src/lib.rs:455–496`), which is the same value in reth v2.3.0 (`https://github.com/paradigmxyz/reth`, `crates/chainspec/src/spec.rs:377–381`). |
| Unknown-chain fee default | `ChainConfig::from_chain_id` also uses Ethereum parameters. |
| Minimum base fee | 1,000,000 wei (`MIN_BASE_FEE`). Every captured mainnet block in [the golden coverage map](../golden/README.md#mainnet-coverage) has this base fee, and in each one the OP base-fee rule alone gives a lower value. |
| `mainnet-schedule-before-rex6`, `testnet-v2-schedule-before-rex6` | The mainnet and testnet v2 MegaETH schedules through Rex5, with the activation times of `mainnet_hardforks()` and `testnet_hardforks()` in `crates/mega-hardforks/src/chain.rs`. Synthetic nonzero Rex5 seeds make these ladder-only inputs valid full genesis configs. |
| `rex6-bootstrap-valid` | Both Rex5 addresses and the Rex6 delay of 3,600 round-trip into the loaded params. |
| `mainnet` | A byte-for-byte copy of `test_data/mainnet/genesis.json` in the public stateless-validator repository (`https://github.com/megaeth-labs/stateless-validator`) at `c0b077047af4eba19796b8158abf5294fd003d4f`. `test_mainnet_genesis_matches_the_canonical_megaeth_schedule` checks that its chain ID, all ten MegaETH activations, the Rex5/Rex6 params, the OP activations, the fee params, and the minimum base fee equal `ChainConfig::mainnet()`. The OP forks through Isthmus are active at genesis, and the fee config comes from the file's `optimism` fields. |
| `testnet` | Testnet v2 genesis, alloc removed. The canonical configuration matches the MegaETH schedule and bootstrap params, OP activations, EIP-1559 fee parameters, and minimum base fee. |
