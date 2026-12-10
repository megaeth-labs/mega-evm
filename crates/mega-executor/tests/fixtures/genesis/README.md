# Genesis fixtures

Pass each JSON file directly to `ChainConfig::from_genesis_json`.
Names in the tables omit `.json`.
Accepted schedules preserve the specified activation times and bootstrap values.
Omitted or null MegaETH timestamps leave the fork unscheduled.

In the tables, `genesis.rs` and `spec.rs` are under `crates/megaeth/chainspec/src/` at mega-reth `c426b89c`, and `chain_spec.rs` is under `crates/stateless-core/src/` at stateless-validator (SV) `c0b07704`.
The 14 distinct mega-reth rejection conditions below are all covered.
Genesis-side panic cases become typed errors in mega-executor.
The schedule checks run after the bootstrap fields are decoded, so a schedule that is both out of order and missing a scheduled fork's bootstrap reports the bootstrap error.

| Rule | mega-reth source | SV behaviour | Fixture and expected result |
| --- | --- | --- | --- |
| 1. Reject a malformed MegaETH timestamp | `genesis.rs:69–77,453–456`, `spec.rs:205–208,850–855` | Rejects during extraction (`chain_spec.rs:93–97,205–211)) | `rex5-time-malformed`, `rex6-time-malformed` → `Json`. `rex5-time-null` → accept, no MegaETH forks. |
| 2. Reject an unknown or miscased MegaETH fork-time key | `genesis.rs:79–89,191–197,264–288` | Not checked (`chain_spec.rs:205–211)) | `unknown-rex-time`, `unknown-mini-rex-time`, `miscased-rex6-suffix`, `miscased-rex6-prefix`, `miscased-mini-rex-time` → `UnknownMegaHardfork` with the exact input key. |
| 3. Reject decreasing timestamps even across omitted forks | `genesis.rs:103–116,332–383`, `spec.rs:211–213,814–847` | Only compares Rex5 with Rex6 (`chain_spec.rs:105–116)) | `decreasing-adjacent` → `Schedule(UnorderedForks)` (Rex 10, Rex1 5). `decreasing-across-gap` → `Schedule(UnorderedForks)` (MiniRex 10, Rex 5). `rex6-before-rex5` → `Schedule(UnorderedForks)` (Rex5 10, Rex6 5). `equal-timestamps` and `rex5-rex6-equal-timestamps` → accept. |
| 4. Require Rex5 when Rex6 is scheduled | `genesis.rs:118–120,401–411`, `spec.rs:795–805` | Rejects (`chain_spec.rs:105–116)) | `rex6-without-rex5` → `Schedule(SkippedRung)` (missing Rex5, scheduled Rex6). |
| 5. Reject supported-by-OP fork keys beyond Isthmus when scheduled | `spec.rs:249–257,474–483`; recognised keys in pinned OP `rust/op-reth/crates/chainspec/src/lib.rs:385–396` | Not checked (`chain_spec.rs:155–175)) | `jovian-time`, `karst-time`, `lagoon-time` → `UnsupportedOpHardfork` with the corresponding fork name. |
| 6. Require the Rex5 sequencer field when Rex5 is scheduled | `genesis.rs:45–49,204–206,499–505`, `spec.rs:74–90` | Requires it (`chain_spec.rs:123–135)) | `rex5-bootstrap-absent`, `rex5-bootstrap-admin-only` → `MissingBootstrap` for Rex5. |
| 7. Require the Rex5 admin field when Rex5 is scheduled | `genesis.rs:45–49,204–206,488–496`, `spec.rs:618–632` | Requires it (`chain_spec.rs:123–135)) | `rex5-bootstrap-sequencer-only` → `MissingBootstrap` for Rex5. |
| 8. Parse the Rex5 sequencer as an address | `genesis.rs:45–47,204–206,508–517`, `spec.rs:74–90` | Rejects malformed input (`chain_spec.rs:123–129)) | `rex5-bootstrap-malformed-sequencer` → `MissingBootstrap` for Rex5. |
| 9. Parse the Rex5 admin as an address | `genesis.rs:45–49,204–206`, `spec.rs:74–90` | Rejects malformed input (`chain_spec.rs:123–129)) | `rex5-bootstrap-malformed-admin` → `MissingBootstrap` for Rex5. |
| 10. Reject a zero Rex5 sequencer | `spec.rs:159–165,268–270,702–721` | Rejects (`chain_spec.rs:130–131)) | `rex5-bootstrap-zero-sequencer` → `InvalidParams` for Rex5, sequencer. |
| 11. Reject a zero Rex5 admin | `spec.rs:159–165,268–270,904–923` | Rejects (`chain_spec.rs:130–131)) | `rex5-bootstrap-zero-admin` → `InvalidParams` for Rex5, admin. |
| 12. Require the Rex6 delay when Rex6 is scheduled | `genesis.rs:61–63,214–216,578–581`, `spec.rs:93–106,782–791` | Requires it (`chain_spec.rs:139–152)) | `rex6-bootstrap-absent` → `MissingBootstrap` for Rex6. |
| 13. Parse the Rex6 delay as an unsigned integer | `genesis.rs:61–63,214–216,584–589`, `spec.rs:876–886` | Rejects malformed input (`chain_spec.rs:139–145)) | `rex6-bootstrap-malformed` → `MissingBootstrap` for Rex6. |
| 14. Reject a zero Rex6 delay | `spec.rs:173–182,272–273,890–900` | Rejects (`chain_spec.rs:146–148)) | `rex6-bootstrap-zero` → `InvalidParams` for Rex6. |
| Require `config.chainId` (MX8 §5.2) | Alloy Genesis defaults it to 1 (`alloy-genesis@2.0.5:src/lib.rs:312–317,1072–1077`) | Same Alloy Genesis default (`chain_spec.rs:92,154)) | `missing-chain-id` → `MissingChainId`. |
| Require the prior behavior-introducing rungs (decision 11.7 B) | `genesis.rs:94–103,387–394`, `spec.rs:654–663` accept gaps. | Not checked (`chain_spec.rs:105–118)) | `skipped-behavior-fork` → `Schedule(SkippedRung)` (missing Rex, scheduled Rex1). `alias-without-base` → `Schedule(SkippedRung)` (missing MiniRex, scheduled MiniRex1). `alias-only-gap` → accept, MiniRex1/2 remain unscheduled. See mega-evm `crates/mega-evm/src/block/hardfork.rs:279–282,313–323` at `9292d09e`. |
| Ignore bootstrap fields for unscheduled forks | `spec.rs:74–81,93–99,552–562,859–871` | Ignores them (`chain_spec.rs:123–152)) | `unscheduled-bootstrap-ignored` and `rex6-unscheduled-bootstrap-ignored` → accept, omit params for the unscheduled forks. |

Unknown or miscased MegaETH fork keys, early ladder decreases, unsupported OP forks, missing chain ID, and skipped behavior-introducing rungs therefore fail here where SV loads them.
Rex5/Rex6-only decreases and bootstrap failures already fail in SV.
The original mega-reth gap test skips only the two aliases and still passes under decision 11.7 B.
The standalone `skipped-behavior-fork` and `alias-without-base` files isolate the stricter acceptance policy.

The executor requires `config.chainId` and rejects skipped behavior-introducing rungs.
It also rejects malformed values for recognized OP schedule and fee keys.
In particular, `regolithTime: "abc"` and a nonnumeric `bedrockBlock` such as `"0x0"` return `Json`, whereas upstream drops the OP fork settings after a decode error.
Malformed `optimism` fields also return `Json` here, while upstream falls back to Ethereum fee parameters when fee decoding fails.
The upstream decoding paths are `rust/op-alloy/crates/rpc-types/src/genesis.rs:24–31,39–42,98–106`.

Paris uses zero terminal total difficulty and retains any `mergeNetsplitBlock`.
Only `eip155Block` schedules Spurious Dragon.
Shanghai, Cancun, and Prague are derived from Canyon, Ecotone, and Isthmus.
The parser ignores `terminalTotalDifficulty`, `eip158Block`, `daoForkBlock`, `shanghaiTime`, `cancunTime`, and `pragueTime` regardless of their types.
The mapping follows pinned OP `rust/op-reth/crates/chainspec/src/lib.rs:346–414`.

| Accepted fixture or output | Expected result and provenance |
| --- | --- |
| `empty-schedule`, `unrelated-config-key` | No MegaETH forks or bootstrap params, following `genesis.rs:252–258,397–398,559–562`. |
| `complete-mega-schedule` | Every input activation and both sets of params. `genesis.rs:224–248,460–478,521–530,566–575`; composed through `spec.rs:214–220,268–274`. |
| `mixed-op-and-mega-forks` | Cancun at 1, Granite at 2, Holocene and MiniRex at 3, and Isthmus and Prague at 6, following `spec.rs:451–472`. The constant fee params use denominator 50 and elasticity 6, from the explicit `optimism` fields and pinned OP `rust/op-reth/crates/chainspec/src/lib.rs:470–478`. |
| `optimism-canyon-fee-params` | Elasticity 6, London denominator 50, Canyon denominator 250, with Canyon active from timestamp 10. Pinned OP `rust/op-reth/crates/chainspec/src/lib.rs:470–495`. |
| Omitted or incomplete `optimism` fee config | Ethereum parameters (denominator 8 and elasticity 2), following pinned OP `rust/op-reth/crates/chainspec/src/lib.rs:455–496` and reth v2.3.0 `crates/chainspec/src/spec.rs:377–380`. |
| Unknown-chain fee default | `ChainConfig::from_chain_id` uses Ethereum parameters, as the mega-reth dev chain does in `crates/megaeth/chainspec/src/lib.rs:44`. |
| Minimum base fee | 1,000,000, from mega-reth `spec.rs:25,279–285`. |
| `mainnet-schedule-before-rex6`, `testnet-v2-schedule-before-rex6` | Historical ladders asserted at `genesis.rs:416–446`. Synthetic nonzero Rex5 seeds make the older ladder-only inputs valid full genesis configs. |
| `rex6-bootstrap-valid` | Rex5 addresses round-trip from `genesis.rs:460–478`; Rex6 delay 3,600 from `genesis.rs:566–575`. |
| `mainnet` | Byte-for-byte SV `test_data/mainnet/genesis.json`. Chain ID, all ten MegaETH activations, and Rex5/Rex6 params match `crates/mega-evm/src/block/chain.rs:20–22,32–57` at `9292d09e`. The OP forks through Isthmus are active at genesis and the fee config is taken from the SV file at lines 21–35. |
| `testnet` | Testnet v2 genesis, alloc removed. The canonical configuration matches the MegaETH schedule and bootstrap params, OP activations, EIP-1559 fee parameters, and minimum base fee. |

All 27 upstream `genesis.rs` test functions have a fixture mapping.
Extractor-only tests map to the matching full-parse outcome.

| Upstream test lines | Fixture coverage |
| --- | --- |
| 224, 252 | `complete-mega-schedule`, `unrelated-config-key` |
| 264, 279 | The two `unknown-*` and three `miscased-*` cases |
| 294 | `mixed-op-and-mega-forks` covers coexistence of supported keys. The extractor ignores Jovian and the full loader rejects it, covered by `jovian-time`. |
| 333, 353, 370, 387, 397, 402 | `decreasing-adjacent`, `decreasing-across-gap`, `equal-timestamps`, `alias-only-gap`, `empty-schedule`, `rex6-without-rex5` |
| 416, 434, 453 | Both `*-schedule-before-rex6` fixtures and `rex5-time-malformed` |
| 460, 481, 489, 500, 509 | `rex6-bootstrap-valid` includes both Rex5 addresses. The remaining tests map to `rex5-bootstrap-absent`, `rex5-bootstrap-sequencer-only`, `rex5-bootstrap-admin-only`, and `rex5-bootstrap-malformed-sequencer`. |
| 521, 534, 541, 551, 559 | `rex6-bootstrap-valid`, `rex6-bootstrap-absent`, `rex6-bootstrap-malformed`, `rex6-unscheduled-bootstrap-ignored`, `unrelated-config-key`. The full parser requires valid delay whenever Rex6 is scheduled. |
| 566, 579, 585 | `rex6-bootstrap-valid`, `rex6-bootstrap-absent`, `rex6-bootstrap-malformed`. |
