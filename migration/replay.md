# Reproduire 05A / Replay 05A

[FR](README.md) · [EN](README.en.md)

FR — Utiliser des dépôts locaux complets aux SHA du [verrou](source.lock.json). Vérifier séparément le SHA de livraison reçu de la MOE. Garder les cinq dépôts Foundation et NovaOS hors de la destination. Le témoin `--reference` désigne exclusivement le témoin NovaOS antérieur. Pour la projection, utiliser `assemble.py build` ou les recettes contrôlées ci-dessous. Un appel brut à Cargo, rustc ou au Makefile à quatre composants ne connaît pas le cinquième reçu. La comparaison suppose un espace privé, sans écriture concurrente et des outils de confiance. Les sorties `novaOS/build` et `novaOS/target` sont exclues de l’identité des sources. Partir de répertoires neufs.

EN — Use complete local repositories at the [locked revisions](source.lock.json). Independently verify the reviewed delivery SHA. Keep all repositories outside the destination. Use `--reference` only for the historical NovaOS control. Build the projection via `assemble.py build` or the checked recipes below. Direct Cargo, rustc and the four-component Makefile do not enforce the fifth receipt. Use trusted tools in a private directory with no concurrent writers. Generated `novaOS/build` and `novaOS/target` are excluded from source identity. Start fresh.

macOS 27.2.1 ARM64, Rosetta, Apple Clang 21, Git, Make, Python 3.15 avec/with `cryptography`, rustup stable déjà installé / already installed (rustc et/and Cargo 1.99.1). Cibles / targets `aarch64-unknown-none-softfloat`, `x86_64-unknown-none`, `x86_64-unknown-uefi`, `aarch64-apple-darwin`, `x86_64-apple-darwin`. Cache Cargo complet / full Cargo cache. Linux local en lecture seule / read-only Linux objects at `97d73c8251226cf27cc6656b4c542869bb8c69fa`. Aucune installation automatique / no automatic installs. Prévoir la réserve de 30 Gio en plus du pic de travail. Allow 30 GiB free in addition to working space.

Définir des chemins physiques absolus / supply absolute physical paths. `BUILD` désigne OS-build. `ROOT` doit être neuf sous BUILD. Pour retrouver les anciennes empreintes sensibles aux chemins, le répertoire relatif d’origine était `NovaFS/lot02b/assembly` sous BUILD. Ne jamais écraser une campagne. A different absolute path can affect historical hashes even when the new pair matches. Preserve the same absolute build path for both passes.

```sh
set -eu
umask 077
: "${OS:?}" "${DRIVERS:?}" "${KERNEL:?}" "${SDK:?}" "${FS:?}" "${UTILS:?}"
: "${BUILD:?}" "${ROOT:?}" "${LINUX:?}"
test "$(git -C "$OS" rev-parse HEAD)" = 53b4f40a147224782073e83781da569dac354ca0
case "$ROOT" in "$BUILD"/*) ;; *) exit 1 ;; esac
df -k "$BUILD"
mkdir "$ROOT"
mkdir "$ROOT/tmp"
export TMPDIR="$ROOT/tmp/" NOVAOS_TMPDIR="$ROOT/tmp"
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 PYTHONDONTWRITEBYTECODE=1
export GIT_NO_REPLACE_OBJECTS=1 GIT_NO_LAZY_FETCH=1 GIT_OPTIONAL_LOCKS=0 GIT_ALLOW_PROTOCOL=file
export RUSTUP_TOOLCHAIN=stable GIT_TERMINAL_PROMPT=0
unset CARGO_TARGET_DIR RUSTFLAGS CARGO_ENCODED_RUSTFLAGS RUSTC RUSTC_WRAPPER RUSTC_WORKSPACE_WRAPPER
unset MAKEFLAGS GNUMAKEFLAGS MAKEFILES
p=$(command -v python3)
t="$DRIVERS/tools"
m="$DRIVERS/migration"
a="$ROOT/assembly"
cd "$DRIVERS"
shasum -a 256 -c migration/SHA256SUMS
"$p" -IB "$m/verify.py" "$OS"
"$p" -IB "$m/project.py" "$OS" "$ROOT/replay" "$ROOT/map.json"
cmp "$ROOT/map.json" "$m/history.json"
export COREUTILS_REPO="$UTILS" NOVAFS_REPO="$FS" NOVASDK_REPO="$SDK"
export NOVAKERNEL_REPO="$KERNEL" ASSEMBLY="$a"
make -j8 -C "$OS/novaOS" assemble
for arch in aarch64 x86_64; do make -j8 -C "$a/novaOS" ARCH="$arch" kernel; done
"$p" -IB "$t/models.py" "$a" "$ROOT/models" --os "$OS" --reference > "$ROOT/models-a.json"
"$p" -IB "$t/witness.py" "$a" "$ROOT/witness" --os "$OS" --reference > "$ROOT/witness-a.json"
"$p" -IB "$t/manager.py" "$a" "$ROOT/witness" "$ROOT/manager" "$OS" --reference > "$ROOT/manager-a.json"
for d in assembly models witness manager; do mv "$ROOT/$d" "$ROOT/before-$d"; done
set -- --os "$OS" --kernel "$KERNEL" --sdk "$SDK" --fs "$FS" --utils "$UTILS"
"$p" -IB "$t/test_assembly.py" --work "$ROOT" "$@" > "$ROOT/negative.json"
"$p" -IB "$t/assemble.py" assemble "$a" "$@"
for arch in aarch64 x86_64; do "$p" -IB "$t/assemble.py" build "$a" "$@" --arch "$arch"; done
"$p" -IB "$t/witness.py" "$a" "$ROOT/witness" --os "$OS" > "$ROOT/witness-b.json"
"$p" -IB "$t/models.py" "$a" "$ROOT/models" --os "$OS" > "$ROOT/models-b.json"
"$p" -IB "$t/manager.py" "$a" "$ROOT/witness" "$ROOT/manager" "$OS" > "$ROOT/manager-b.json"
cmp "$ROOT/manager-a.json" "$ROOT/manager-b.json"
diff -rq "$ROOT/before-manager/aarch64-unknown-none-softfloat/fixtures" "$ROOT/manager/aarch64-unknown-none-softfloat/fixtures"
diff -rq "$ROOT/before-manager/x86_64-unknown-none/fixtures" "$ROOT/manager/x86_64-unknown-none/fixtures"
for arch in aarch64-unknown-none-softfloat x86_64-unknown-none; do
  for actor in gestionnaire pair; do
    f="$arch/$arch/release/$actor"
    cmp "$ROOT/before-manager/$f" "$ROOT/manager/$f"
  done
done
"$p" -IB "$t/assemble.py" check "$a" "$@"
(cd "$a" && "$p" -B components/novacoreutils.py run -- sh novaOS/boot/diagnostic-5w/construire.sh novaOS/build/04b-5w)
PATH="$(dirname "$p"):/usr/bin:$PATH" "$p" -B "$a/components/check_sdk_registry.py" "$OS"
"$p" -IB "$t/compare.py" "$OS" "$ROOT/before-assembly" "$a" \
  --witness "$ROOT/witness-a.json" "$ROOT/witness-b.json" \
  --models "$ROOT/models-a.json" "$ROOT/models-b.json" \
  --witness-dirs "$ROOT/before-witness" "$ROOT/witness" \
  --model-dirs "$ROOT/before-models" "$ROOT/models" > "$ROOT/comparison.json"
"$p" -IB "$t/host_inputs.py" "$a" "$ROOT/models" "$ROOT/traces" "$OS" > "$ROOT/host-inputs.json"
"$p" -IB "$t/consumers.py" "$a" "$ROOT/models" "$ROOT/before-models" \
  "$ROOT/comparison.json" "$ROOT/host-inputs.json" "$ROOT/manager-b.json" > "$ROOT/consumers.json"
"$p" -IB "$t/provenance.py" "$a" "$ROOT/package" "$LINUX" \
  "${CARGO_HOME:-$HOME/.cargo}/registry/cache" --os "$OS" > "$ROOT/provenance.json"
"$p" -IB "$t/prefix.py" "$a" "$ROOT/tmp" "$OS" > "$ROOT/prefix.json"
"$p" -IB "$t/assemble.py" check "$a" "$@"
for name in negative comparison host-inputs consumers provenance prefix; do
  cmp "$ROOT/$name.json" "$m/evidence/$name.json"
done
cmp "$ROOT/manager-b.json" "$m/evidence/manager.json"
df -k "$BUILD"
```

FR — Les comparaisons finales exigent les résultats publiés, y compris les empreintes historiques. En cas d’écart, distinguer la comparaison des deux arbres au même chemin de celle avec une exécution antérieure. Consigner l’écart et suspendre toute conclusion non démontrée. Conserver les preuves puis retirer uniquement ses intermédiaires vérifiés sans consommateur. Les sorties de laboratoire 4D ne doivent pas être installées.

EN — Final comparisons require the published evidence including historical hashes. Investigate any deviation separately for the same-path pair and the earlier run. Record it before claiming equivalence. Retain the evidence and remove only verified disposable intermediates with no consumers. Never install the 4D laboratory outputs.
