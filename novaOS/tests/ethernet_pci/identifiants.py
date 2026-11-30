"""Reproduire le périmètre PCI et la sélection NovaOS depuis la révision Linux citée."""

import argparse
import csv
import io
from pathlib import Path
import re
import subprocess

REFERENCE = "97d73c8251226cf27cc6656b4c542869bb8c69fa"
OUTPUT = Path(__file__).resolve().parents[2] / "user/ethernet-pci"
FAMILIES = (
    ("alx", "atheros/alx", "main.c", "reg.h", "ATTANSIC", "1969", "ALX_DEV_ID_"),
    ("e1000e", "intel/e1000e", "netdev.c", "hw.h", "INTEL", "8086", "E1000_DEV_ID_"),
)


def extract(repo, family):
    label, directory, source, header, vendor, number, prefix = family

    def read(name):
        obj = f"{REFERENCE}:drivers/net/ethernet/{directory}/{name}"
        return subprocess.check_output(
            ["git", "--no-optional-locks", "-C", repo, "show", obj], text=True
        )

    source = re.sub(r"/\*.*?\*/", "", read(source), flags=re.S)
    exports = re.findall(r"MODULE_DEVICE_TABLE\(pci,\s*(\w+)\);", source)
    if len(exports) != 1:
        raise ValueError(f"{directory}: table exportée absente ou ambiguë")
    table = re.search(
        rf"static const struct pci_device_id\s+{exports[0]}\[\]\s*=\s*\{{(.*?)\n\}};",
        source,
        re.S,
    )
    if not table:
        raise ValueError(f"{directory}: définition de la table absente")
    body = table[1].strip()
    entries = re.findall(r"\{([^{}]*)\}", body)
    if not entries or entries.pop().strip() or re.sub(r"\{[^{}]*\}|,|\s", "", body):
        raise ValueError(f"{directory}: format de table non reconnu")
    values = dict(
        re.findall(
            r"^#define\s+(" + prefix + r"\w+)\s+(0x[0-9a-fA-F]+)\b", read(header), re.M
        )
    )
    results = {}
    for entry in entries:
        match = re.fullmatch(
            rf"\s*PCI_VDEVICE\(\s*{vendor},\s*({prefix}\w+)\)\s*"
            r"(?:,\s*\.driver_data\s*=\s*(\w+)\s*)?,?\s*",
            entry,
        )
        if not match:
            raise ValueError(f"{directory}: entrée non décodée")
        symbol, variant = match.groups()
        product = int(values[symbol], 16)
        if product in results:
            raise ValueError(f"{directory}: identifiant dupliqué")
        quirk = variant == "ALX_DEV_QUIRK_MSI_INTX_DISABLE_BUG"
        if label == "alx" and variant and not quirk:
            raise ValueError("Particularité ALX inconnue")
        if label == "e1000e" and not (variant or "").startswith("board_"):
            raise ValueError("Groupe Intel absent")
        results[product] = (
            number,
            f"{product:04x}",
            label,
            symbol.removeprefix(prefix),
            variant.removeprefix("board_") if label == "e1000e" else "alx",
            int(quirk),
        )
    return dict(sorted(results.items()))


def generate(repo):
    with (OUTPUT / "profils.csv").open() as f:
        profiles = list(csv.DictReader(f))
    keys = [(r["vendor"], r["device"], r["revision"]) for r in profiles]
    if len(keys) != len(set(keys)):
        raise ValueError("Plusieurs profils pour la même révision")
    catalogue = io.StringIO(newline="")
    writer = csv.writer(catalogue, lineterminator="\n")
    writer.writerow(
        (
            "vendor",
            "device",
            "famille",
            "variante_reference",
            "groupe_reference",
            "quirk_msi_intx_disable",
            "profils_novaos_par_revision",
        )
    )
    facts = "// Identifiants PCI numériques. Provenance et génération : tests/ethernet_pci/identifiants.py.\n"
    tables = []
    observed = set()
    for family in FAMILIES:
        entries = extract(repo, family)
        numbers = list(entries)
        lines = [
            "    " + ", ".join(f"0x{v:04x}" for v in numbers[i : i + 8]) + ","
            for i in range(0, len(numbers), 8)
        ]
        tables.append(
            f"pub const {family[0].upper()}: &[u16] = &[\n"
            + "\n".join(lines)
            + "\n];\n"
        )
        for row in entries.values():
            matched = [
                r
                for r in profiles
                if (r["vendor"], r["device"], r["famille"]) == row[:3]
            ]
            observed.update((r["vendor"], r["device"], r["revision"]) for r in matched)
            writer.writerow(
                (*row, "|".join(r["revision"] + ":" + r["profil"] for r in matched))
            )
    if observed != set(keys):
        raise ValueError("Profil hors du périmètre matériel de référence")
    facts += (
        "\n".join(tables)
        + "\npub const PROFILS: &[(u16, u16, u8, super::Profil)] = &[\n"
    )
    for r in profiles:
        facts += f'    (0x{r["vendor"]}, 0x{r["device"]}, 0x{r["revision"]}, super::Profil::{r["profil"]}),\n'
    return {"identifiants.rs": facts + "];\n", "perimetre.csv": catalogue.getvalue()}


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("linux", type=Path)
    p.add_argument("--check", action="store_true")
    args = p.parse_args()
    for name, result in generate(args.linux).items():
        target = OUTPUT / name
        if not args.check:
            target.write_text(result)
        elif result != target.read_text():
            raise SystemExit("Inventaire PCI divergent : " + name)
