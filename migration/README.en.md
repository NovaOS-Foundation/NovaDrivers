# NovaDrivers v0.25.0 · Source extraction 05A

[Français](README.md) · [Replay](replay.md) · [Inventory](inventory.json) · [Original document context](sources.md)

**Recommendation for review.** Accept the source projection and review system integration separately. Both kernels and all paired products matched. A complete build still requires the pinned external NovaOS assembly. Device admission is unchanged.

## Ownership and dependencies

The [exact scope](scope.json) has 165 driver paths plus the shared MIT notice `novaOS/LICENSE`. Only the 165 paths are imported. The notice is checked against the shared copy. Git paths and modes are preserved. The final scope adds three dedicated tools to the initial 163 paths, the PCI ID generator, E2400 package builder and host checker. External inputs retain their original owners.

| Under `novaOS/` | Responsibility | Boundary |
|---|---|---|
| `libs/catalogue-pilotes`, `libs/gestionnaire-pilotes` | Parsing, selection, simulated management, tests, public vectors and six documents | Outside UEFI the catalogue uses `user/novaauth` with `distribution-lab`, which depends on NovaFS. The cycle test reads the integrator’s `docs/gestionnaire-pilotes/cycle-et-ipc.md`. Original qualification outputs stay there. |
| `user/devices.rs`, `device_*`, `edu*`, `nvme_{driver,manager,ipc,protocol,diagnostic}.rs` | Managers, EDU and NVMe actors and private protocols | Block services, `nvme_block`, `nvme_rw_block` and `nvme_client` remain in NovaOS. The diagnostic test follows the driver. The privileged controller test stays with system integration. |
| `user/virtio_net`, `net_preparation.rs`, `ethernet/adaptateur.rs`, `gestionnaire-4d` | VirtIO network driver, lease adapter, lab manager and peer | `backend.rs`, `canal.rs`, shared messages, network services and protocols remain with NovaOS pending NovaNet. Privileged block transport belongs to NovaKernel. |
| `user/ethernet-pci`, `user/killer-e2400`, dedicated tests | ALX B0, Intel TGP, 82574L, tables, models, descriptors and lab package | Tests use `tests/ethernet_v1/lib.rs`. PCI models also consume broker code from NovaKernel. Mixed image, network and VM campaigns remain with the integrator. |
| `user/input/{driver,hid,set2}.rs` | Keyboard actor, HID and Set 2 decoding | Focus, composition, session and mixed `input_6d` tests remain with NovaOS. USB ownership is unchanged. |

### Dependency graph

Arrows point to suppliers. Build and test dependencies confer no runtime privileges.

```text
NovaOS assembly -> NovaKernel + NovaSDK + NovaFS + NovaCoreUtils + NovaDrivers
NovaKernel Rust includes -> NovaDrivers private formats and decoders
NovaDrivers actors -> NovaSDK ABI, calls and runtime + NovaOS service sources
gestionnaire-4d -> gestionnaire-pilotes -> catalogue-pilotes
non-UEFI catalogue -> novaos-identity / distribution-lab -> NovaFS
5W UEFI -> catalogue-pilotes + public vectors
E2400 tests -> ethernet_v1 + simulated manager + lab identity
PCI tests -> NovaKernel port_oem and suivi_irq
```

Eight direct kernel inclusions use seven files. Discovery reads `device_inventory.rs`. EDU, VT-d and NVMe processes read `edu_protocol.rs`, `edu_dma_protocol.rs` and `nvme_protocol.rs`. Input reads `hid.rs` and dynamic recovery reads `reprise_wire.rs`. Both `port_oem.rs` and `mac_passif.rs` use `lecture_bornee.rs`, which also reads selection and IDs. Some paths are conditional. Privileged access, brokering, capability enforcement and revocation stay in NovaKernel. NovaSDK retains `abi/input.rs`, `abi/files.rs`, `user/storage/runtime.rs` and other public contracts. At runtime each actor retains only the channels, copies and rights allowed by its profile.

Kernel and Drivers read sources in both directions. The system builder materializes paths first, builds user programs and embeds them. PCI tests reuse individual kernel modules. No production source supplier needs a completed kernel first. Keeping version selection in the integrator avoids a new version cycle.

The [matrix](evidence/consumers.json) distinguishes compiler inputs from 256 candidate textual references. It lists all 166 paths. Dependency records mention 124, including separate dependency-only traces for four direct tests per ISA. Conditional readers, generators, scripts and documentation still need review before removal. An empty field does not authorize removal. The next integration must cover kernel inclusions, 5W, direct Cargo users, programs built by `build.rs` and historical recipes that read Git.

## History, recovery and licensing

The [NovaOS base](https://github.com/NaviStorm/NovaOS/tree/53b4f40a147224782073e83781da569dac354ca0) supplies the old revisions. The [projection](https://github.com/NovaOS-Foundation/NovaDrivers/tree/bc05043d405fddbaa903f1c9953d6d6a72fa7082) has tree `bb50ec15ba53067a05f7385baff3d85a7a775966`. The [proof lock](source.lock.json) pins the four components, dependencies, indexes and assembly inputs for this comparison only.

The [mapping](history.json) covers all 634 ancestors including the base. Nine have no selected content yet, 570 collapse without a distinct state or parent and 55 produce projected commits. Paths predating the `novaOS/` reorganization are normalized. Verification covers trees, modes, relevant parents, authors, committers, dates, encodings and messages. Original signatures remain attached to original objects. Projection from the independent restore and replay from NovaOS produced identical maps and tips. Eleven additional revisions affecting these paths outside this ancestry remain in backup.

The [restore record](evidence/recovery.json) covers the encrypted independent SSD chain and a 183-object increment. Checks covered 122 refs, 1,122 commits including 86 private commits, 27,652 objects and ten local states in isolation. Strict full fsck passed. Automatic session refs and ignored build caches are outside the inventory. No private development lineage was projected. The destination remains private with one permanent branch. The delivery backup is checked separately after the final commit.

The [MIT notice](../novaOS/LICENSE) is unchanged. The [dependency record](evidence/provenance.json) verifies 70 distinct registry archives from four driver Cargo locks and hashes available notice files. This includes conditional dependencies. Preserve applicable terms, including BSD and Unicode, when distributing. Check `r-efi` separately if shipped, as no separate notice matched the scanned names. NovaFS remains MPL-2.0. No Linux implementation was copied. The PCI generator checked both outputs against its pinned Linux revision. Repeated-byte seeds, public keys and fixture signatures are for laboratory use only.

## Differential evidence

The [comparison](evidence/comparison.json) uses fresh sequential builds at the same path with identical tools and options. The reference exports the four NovaOS locks. The projection excludes the 165 legacy paths at export and obtains them exclusively from verified NovaDrivers Git objects. The 8,094 checked inputs excluding JSON receipts and build outputs share digest `4a9e7d2c7474e9a8038a3de64124ceeca2aacf1e8692599f016c62b72691455f`. Both receipts are installed after verification. The recorded system receipt preserves exact serialization and cannot supply missing objects.

| Byte-identical comparisons | AArch64 | x86_64 |
|---|---:|---:|
| Ordinary products including kernels | 55 | 57 |
| Bare witnesses including already counted `devices.bin` | 3 | 12 |
| Model libraries and witnesses | 8 | 8 |
| Darwin Cargo test executables | 16 | 16 |
| [4D manager and peer](evidence/manager.json) | 2 | 2 |
| Total comparisons | 84 | 95 |

These 179 comparisons represent 173 distinct digests. All 112 ordinary products also match 04C. Kernel dep-info alone misses separate rustc invocations by the builder. [Witnesses](../tools/witness.py) and [direct traces](evidence/host-inputs.json) supplement it. Each `devices.bin` also matches the ordinary product. The two default 4D actors use temporary public test signatures over the VirtIO witness. The x86 build does not exercise the 4F recovery variant. No bare actor ran. Standard 5W consumes 15 projected inputs. Its new PE and dependency list match 04C. The other five auxiliary 5U/5I products had no relevant change requiring a rebuild.

On each tree and each Darwin ISA, 152 CPU tests passed. Catalogue contributed 26, manager 33, E2400 44, PCI 27, input 12, VirtIO 8 and NVMe 2. One catalogue benchmark was intentionally ignored. ARM64 ran natively and x86_64 under Rosetta. The [registry](evidence/registry.txt) confirms nine ABI tests, 48 selectors, C/C++ consumers and five documentation record tests. The [25 provenance cases](evidence/negative.json) include three acceptances and 22 refusals. No refusal reached the Make sentinel. Real `make -j8` builds were checked separately. The missing-object case actually omits the blob from the temporary repository.

### Exceptions and scope

- The initial reference command omitted both libraries’ documented software crypto flags. Compiling `poly1305` for bare x86 stopped with SIGTRAP. The documented profile succeeds on both trees. The compiler signal’s internal cause is unknown.
- The first VirtIO witness incorrectly used `demo.ld` and exceeded its limit. The comparison uses the builder’s `novafs/service.ld` for that port, preserving the bound. The default Homebrew rustc lacked bare `core` for the first 4D attempt. The recipe selects the installed stable compiler explicitly.
- The [prefix experiment](evidence/prefix.json) reproduces both E2400 hashes by varying only the Rust source prefix. The historical prefix reproduces the package ELF exactly. Historical signatures were preserved. Arbitrary build paths can change results.
- Existing experimental limits and descriptor ranges (including `os_before=[0,21,0]` where present) still apply. The two legacy SDK 0.2.0 ELFs remain unreproduced. Registry checks use Apple Clang. Homebrew libc++ and historical 5U rustfmt limitations remain open. No full 5U rerun, failure campaigns, QEMU, physical boot or installation. No new DMA or IRQ rights. Physical A8 remains closed. The `33bfa7c6` freeze and paused ports remain in force.

## Proposed next integration, subject to review

1. In a later NovaOS branch pin the verified **delivery** commit, tree and projection. Import 165 paths, verify the shared notice independently and reject overlapping ownership. The proof tool fixes an old system base and must stay outside the production dependency chain.
2. Require local object export, a receipt after full checks and gates before parallel Make, Cargo, rustc, 5W, direct consumers and the private-index registry. Preserve the paths expected by `kernel/build.rs`. Redirect or reject direct builds from incomplete sources.
3. Qualify changes only. Decide integration and removal separately after checking each consumer, original record, link and restore. Consult historical documents in their original context. Run Git-dependent historical procedures at the revision of their evidence.

**Rollback today.** Continue building the stated NovaOS base with its four locks. No switchover occurred. Retain the delivery and evidence. If needed restore the verified bundle into a fresh directory, check its commit, tree, strict fsck and manifest. No history rewrite is necessary.
