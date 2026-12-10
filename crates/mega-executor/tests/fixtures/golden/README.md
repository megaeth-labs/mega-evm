# Golden vectors

`environment.json` records block environment cases.
`receipt-root.json` holds a mixed deposit and EIP-1559 receipt set evaluated across the Regolith and Canyon boundaries.
`header-assembly.json` holds synthetic empty blocks covering withdrawals, requests, blob fields, and complete header RLP.
`fork-boundaries.json` covers above-floor fee transitions, pre-Holocene attributes, and a versioned Regolith deposit with logs.
`schedule-answers.txt` records every fork query, the resolved fork at each activation boundary, the bootstrap parameters and the schedule verdict of each hardfork configuration the workspace builds, including every genesis fixture; `MEGA_EXECUTOR_BLESS=1` rewrites it.
`mainnet.json` includes 6 of the 63 blocks in the mega-evme corpus, covering blocks 853802, 1708174, 2052680, 2053779, 6780842, and 29604510.

Genesis objects use Geth field names.
For synthetic headers, fill fields missing from the parent or header input with `Header::default()` and set the supplied overrides.
The above-floor base fee case reuses the binding case with the listed parent base fee override.
The rejection case applies its genesis config overrides to the environment fixture.
Select the fork in each extra-data case explicitly when constructing the test schedule.
Jovian encoding was captured from the helper called by the sequencer's dormant Jovian branch.
The fork-boundary oracle and test insert the synthetic Jovian activation directly into a valid schedule.
Genesis loading still rejects a scheduled Jovian fork.

The assembly cases share the transaction, receipt, gas and state-root inputs under `inputs`.
For Isthmus, pass the parent withdrawals root when there is no storage change.
When storage changes, the L2ToL1MessagePasser slot 1 moves from 0 to 7 and the upstream assembler reads the zero root returned by `NoopProvider`.
That root is a stand-in for a commitment engine result and tests the header's preference for the supplied root over the distinct parent root.

## Mainnet coverage

Each row identifies a member of [the mega-evme corpus manifest](../../../../../bin/mega-evme/tests/fixtures/corpus/manifest.json).
Every member contains the child and its hash-linked parent as cached RPC block responses.
All 63 children are on Isthmus and have Ecotone blob fields (`excessBlobGas = 0`, `blobGasUsed = 0`), an Isthmus `requestsHash` equal to SHA-256 of empty input, and Holocene `extraData = 0x00000000fa00000001`.
The MegaETH spec rung comes from the matching manifest entry.
MiniRex1 uses Equivalence behavior and MiniRex2 uses MiniRex behavior.
Deposits count child transactions whose captured `type` is `0x7e`.
“Parent root” indicates that the child's Isthmus L2ToL1MessagePasser storage root matches the parent's, so the observed result agrees with carry-forward.
Equal header values by themselves do not identify the assembler's internal storage-update path.
The synthetic fixture explicitly exercises both Isthmus paths.

The floor of 1,000,000 binds for all 63 parent/child pairs.
The upstream run compared the delegate's lower result to the floored MegaETH result and the child's `baseFeePerGas`.
The SV archive at `c0b07704:test_data/mainnet.tar.zst` contains the same 63 child hashes and all 63 parents.
Its paired headers and decoded transaction types corroborate the map and add no additional block cases.

| Block | Manifest member | Spec rung | Parent captured | Parent root | Deposits | Empty |
| --- | --- | --- | --- | --- | ---: | --- |
| 853802 | `853802.cache.json` | MiniRex | yes | same | 1 | no |
| 1708174 | `1708174.cache.json` | MiniRex | yes | same | 2 | no |
| 2045117 | `2045117.cache.json` | MiniRex | yes | same | 1 | no |
| 2052680 | `2052680.cache.json` | MiniRex1 | yes | same | 1 | no |
| 2053779 | `2053779.cache.json` | MiniRex2 | yes | same | 2 | no |
| 3224158 | `3224158.cache.json` | Rex | yes | same | 1 | no |
| 3451849 | `3451849.cache.json` | Rex | yes | same | 1 | no |
| 6780842 | `6780842.cache.json` | Rex1 | yes | same | 1 | no |
| 7057359 | `7057359.cache.json` | Rex1 | yes | same | 1 | no |
| 7193432 | `7193432.cache.json` | Rex1 | yes | same | 1 | no |
| 7448989 | `7448989.cache.json` | Rex2 | yes | same | 1 | no |
| 7487457 | `7487457.cache.json` | Rex2 | yes | same | 1 | no |
| 7921084 | `7921084.cache.json` | Rex2 | yes | same | 1 | no |
| 7942160 | `7942160.cache.json` | Rex2 | yes | same | 1 | no |
| 8013460 | `8013460.cache.json` | Rex2 | yes | same | 1 | no |
| 8046913 | `8046913.cache.json` | Rex2 | yes | same | 1 | no |
| 8064067 | `8064067.cache.json` | Rex2 | yes | same | 1 | no |
| 8587332 | `8587332.cache.json` | Rex2 | yes | same | 1 | no |
| 8652636 | `8652636.cache.json` | Rex2 | yes | same | 1 | no |
| 8715810 | `8715810.cache.json` | Rex2 | yes | same | 1 | no |
| 10108963 | `10108963.cache.json` | Rex3 | yes | same | 2 | no |
| 12747297 | `12747297.cache.json` | Rex3 | yes | same | 1 | no |
| 12956090 | `12956090.cache.json` | Rex3 | yes | same | 1 | no |
| 14104013 | `14104013.cache.json` | Rex4 | yes | same | 1 | no |
| 14924732 | `14924732.cache.json` | Rex4 | yes | same | 1 | no |
| 15052089 | `15052089.cache.json` | Rex4 | yes | same | 1 | no |
| 15197778 | `15197778.cache.json` | Rex4 | yes | same | 1 | no |
| 15212274 | `15212274.cache.json` | Rex4 | yes | same | 1 | no |
| 15365484 | `15365484.cache.json` | Rex4 | yes | same | 1 | no |
| 15890682 | `15890682.cache.json` | Rex4 | yes | same | 1 | no |
| 16095618 | `16095618.cache.json` | Rex4 | yes | same | 1 | no |
| 16511216 | `16511216.cache.json` | Rex4 | yes | same | 1 | no |
| 16543519 | `16543519.cache.json` | Rex4 | yes | same | 1 | no |
| 17352967 | `17352967.cache.json` | Rex4 | yes | same | 1 | no |
| 17822091 | `17822091.cache.json` | Rex4 | yes | same | 1 | no |
| 17834989 | `17834989.cache.json` | Rex5 | yes | same | 1 | no |
| 18138664 | `18138664.cache.json` | Rex5 | yes | same | 1 | no |
| 18402396 | `18402396.cache.json` | Rex5 | yes | same | 1 | no |
| 18751390 | `18751390.cache.json` | Rex5 | yes | same | 1 | no |
| 18843279 | `18843279.cache.json` | Rex5 | yes | same | 1 | no |
| 18922221 | `18922221.cache.json` | Rex5 | yes | same | 1 | no |
| 19004244 | `19004244.cache.json` | Rex5 | yes | same | 1 | no |
| 19010529 | `19010529.cache.json` | Rex5 | yes | same | 1 | no |
| 20513790 | `20513790.cache.json` | Rex5 | yes | same | 1 | no |
| 21945032 | `21945032.cache.json` | Rex5 | yes | same | 1 | no |
| 22016777 | `22016777.cache.json` | Rex5 | yes | same | 2 | no |
| 22018358 | `22018358.cache.json` | Rex5 | yes | same | 1 | no |
| 22815990 | `22815990.cache.json` | Rex5 | yes | same | 1 | no |
| 23000533 | `23000533.cache.json` | Rex5 | yes | same | 1 | no |
| 23001113 | `23001113.cache.json` | Rex5 | yes | same | 1 | no |
| 24829789 | `24829789.cache.json` | Rex6 | yes | same | 1 | no |
| 24985394 | `24985394.cache.json` | Rex6 | yes | same | 1 | no |
| 25086401 | `25086401.cache.json` | Rex6 | yes | same | 1 | no |
| 26682905 | `26682905.cache.json` | Rex6 | yes | same | 1 | no |
| 27167408 | `27167408.cache.json` | Rex6 | yes | same | 1 | no |
| 27670576 | `27670576.cache.json` | Rex6 | yes | same | 1 | no |
| 27985540 | `27985540.cache.json` | Rex6 | yes | same | 1 | no |
| 28102900 | `28102900.cache.json` | Rex6 | yes | same | 1 | no |
| 28107033 | `28107033.cache.json` | Rex6 | yes | same | 2 | no |
| 28329186 | `28329186.cache.json` | Rex6 | yes | same | 1 | no |
| 28399774 | `28399774.cache.json` | Rex6 | yes | same | 1 | no |
| 29100622 | `29100622.cache.json` | Rex6 | yes | same | 1 | no |
| 29604510 | `29604510.cache.json` | Rex6 | yes | same | 1 | no |

The corpus lacks empty blocks, changed L2ToL1MessagePasser storage roots, pre-Canyon receipt encoding, Canyon's fixed empty withdrawals root, pre-Ecotone blob omission, nonzero input excess blob gas, pre-Holocene extra-data behavior, Jovian encoding, and Engine attributes carrying `minBaseFee`.
It also lacks a block where the unfloored next base fee exceeds 1,000,000.

## Provenance

The synthetic oracle ran in `/Users/cz/work/mega-executor/scratch/j0` with the copied mega-reth lockfile and path dependencies into `ro-mega-reth`.
Paths under `crates/` in the table refer to mega-reth `c426b89c`; paths under `rust/` refer to its locked Optimism revision `f67d87cd5c9992b62d215c043917b94e3f019629`.

```sh
# From the worktree.
zstd -dc ../ro-sv/test_data/mainnet.tar.zst | python3 ../../scratch/j0/corpus.py
# From the scratch directory.
cargo +nightly-2026-04-23 run --offline --locked --bin j0-upstream-oracle -- ../../repos/wt-b/crates/mega-executor/tests/fixtures/genesis/mainnet.json
cargo +nightly-2026-04-23 run --offline --locked --bin round3 > round3-oracle.json
cmp round3-oracle.json ../../repos/wt-b/crates/mega-executor/tests/fixtures/golden/fork-boundaries.json
```

| Fixture and expected fields | Upstream source |
| --- | --- |
| `mainnet.json`, each listed `expected_header_fields` entry | Captured child header field of the same name and block number in the listed manifest member. The scratch run also verified `Header::hash_slow()` against all 63 child hashes and every parent's hash against the child's `parentHash`. |
| Coverage map spec, parent, roots, extra data, blob fields, requests, deposits, and empty flag | Per-row manifest `spec`, captured parent/child `hash` and `parentHash`, child/parent `withdrawalsRoot`, child `extraData`/`excessBlobGas`/`blobGasUsed`/`requestsHash`, and child `transactions` and their `type` fields. OP activations are from SV `test_data/mainnet/genesis.json:21–28`. The floor check uses mega-reth `crates/megaeth/chainspec/src/spec.rs:279–285` on each captured pair. |
| `receipt-root.json`, `expected_receipts_root` at timestamps 9, 10, and 20 | Scratch output of `calculate_receipt_root_no_memo_optimism` in `rust/op-reth/crates/consensus/src/proof.rs:45–77`, called by the MegaETH assembler at `crates/megaeth/primitives/src/evm/block.rs:239–243`. Only the Regolith-before-Canyon case strips the nonce. |
| `environment.json`, both `expected_base_fee_per_gas` values and `expected_unfloored_base_fee_per_gas` | Scratch output of `MegaethEvmConfig::next_evm_env` at `crates/megaeth/primitives/src/evm/config.rs:243–250` and the unfloored OP delegate at `rust/op-reth/crates/chainspec/src/lib.rs:294–302`. The floor is applied at `crates/megaeth/chainspec/src/spec.rs:279–285,319–322`. |
| `environment.json`, header-mode `excess_blob_gas` and `blob_gasprice` | Scratch output of `MegaethEvmConfig::evm_env` at `crates/megaeth/primitives/src/evm/config.rs:238–241`, through `rust/alloy-op-evm/src/env.rs:97–104,136–139`. |
| `environment.json`, four `expected_extra_data` values | Scratch output of `get_holocene_extra_data` and `get_jovian_extra_data` at `rust/op-alloy/crates/rpc-types-engine/src/attributes.rs:112–149`, called by `crates/megaeth/engine/src/mini_block/context.rs:305–318`. Each fork has an explicit params case and a zero params case using the supplied defaults. |
| `environment.json`, pre-Jovian `outcome` and `field` | The mega-reth test supplies `Some(0)` and asserts rejection names `minBaseFee` at `crates/megaeth/node/src/add_ons.rs:975–990`. |
| `header-assembly.json`, `expected` for all four cases | Scratch output of `MegaethBlockAssembler::assemble` at `crates/megaeth/primitives/src/evm/block.rs:218–314`, including header hash and RLP encoded using the locked Alloy header. The `blob_env` comes from `MegaethEvmConfig::next_evm_env` (`crates/megaeth/primitives/src/evm/config.rs:243–250)). The updated case uses the upstream provider stand-in at `crates/storage/storage-api/src/noop.rs:569–576`. |
| `fork-boundaries.json`, child base fees | `MegaethEvmConfig::next_evm_env` in `crates/megaeth/primitives/src/evm/config.rs:243–250` with the synthetic fork schedule. Jovian fee calculation is in `rust/op-reth/crates/chainspec/src/basefee.rs:42–75`. |
| `fork-boundaries.json`, pre-Holocene fee rejection | The oracle compiles and runs the guard extracted verbatim from `crates/megaeth/node/src/add_ons.rs:770–774` with the upstream `EngineObjectValidationError` type. |
| `fork-boundaries.json`, pre-Holocene extra data | `MegaethEvmConfig::context_for_next_block` in `crates/megaeth/primitives/src/evm/config.rs:168–187` forwards the supplied bytes into the block execution context. |
| `fork-boundaries.json`, Regolith receipt root | `calculate_receipt_root_no_memo_optimism` in `rust/op-reth/crates/consensus/src/proof.rs:45–77` with a failed deposit, log bloom, nonce, and version. |
