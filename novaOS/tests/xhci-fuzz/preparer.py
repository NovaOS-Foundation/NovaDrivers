#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Assemble le banc de fuzzing USB à partir des sources livrées.

Le pilote (NovaDrivers) et le côté noyau (NovaKernel) sont compilés tels quels pour
l'hôte. Seuls changent les points listés dans SUBSTITUTIONS ; chacun doit être trouvé
exactement une fois, sinon l'assemblage s'arrête.
"""
import argparse, pathlib, shutil

p = argparse.ArgumentParser()
p.add_argument("--drivers", required=True, type=pathlib.Path)
p.add_argument("--noyau", required=True, type=pathlib.Path)
p.add_argument("--sdk", required=True, type=pathlib.Path)
p.add_argument("dest", type=pathlib.Path)
a = p.parse_args()
ici = pathlib.Path(__file__).resolve().parent
a.dest.mkdir(parents=True, exist_ok=True)
arbre = a.dest / "arbre"
if arbre.exists():
    shutil.rmtree(arbre)

def copier(src, dst):
    dst.parent.mkdir(parents=True, exist_ok=True)
    (shutil.copytree if src.is_dir() else shutil.copyfile)(src, dst)

copier(a.drivers / "novaOS/libs/xhci", arbre / "libs/xhci")
copier(a.drivers / "novaOS/user/usb", arbre / "user/usb")
copier(a.sdk / "novaOS/abi", arbre / "abi")
copier(a.noyau / "novaOS/kernel/src/hardware/usb", arbre / "kernel/src/hardware/usb")
copier(ici / "src/runtime.rs", arbre / "user/storage/runtime.rs")

U = "kernel/src/hardware/usb/"
SUBSTITUTIONS = [
    ("libs/xhci/Cargo.toml", "[workspace]\n", ""),
    # Attente entre deux lectures : 10 ms au lieu de 10 µs, mêmes délais au total.
    ("libs/xhci/src/controleur.rs", "const PAS: u32 = 10;", "const PAS: u32 = 10_000;"),
    # Entrée du programme et file unique : appelées par le banc.
    ("user/usb/pilote.rs", "#![no_std]\n#![no_main]\n", ""),
    ("user/usb/pilote.rs", '#[unsafe(no_mangle)]\nextern "C" fn run() -> !', "pub fn run() -> !"),
    # Registres : ceux du faux contrôleur. Les gardes qui précèdent restent.
    (U + "mod.rs", "unsafe { core::ptr::read_volatile((va + o as usize) as *const u32) }", "{ let _ = va; crate::materiel::registre_lire(o) }"),
    (U + "mod.rs", "unsafe { core::ptr::write_volatile((va + o as usize) as *mut u32, v) }", "{ let _ = va; crate::materiel::registre_ecrire(o, v) }"),
    # Traduction des touches : hors du banc.
    (U + "mod.rs", "pub(crate) mod clavier;\n", ""),
]
for f, avant, apres in SUBSTITUTIONS:
    t = (arbre / f).read_text()
    if t.count(avant) != 1:
        raise SystemExit(f"{f} : « {avant[:60]} » trouvé {t.count(avant)} fois, une attendue")
    (arbre / f).write_text(t.replace(avant, apres))

# Remise à neuf des états du noyau entre deux essais, ajoutée en fin de fichier.
AJOUTS = {
    "mod.rs": "pub(crate) fn neuf() { for b in &BAUX { *b.lock() = None; } for t in TITULAIRES.iter().chain(&CLES).chain(&VIE) { t.store(0, Ordering::Relaxed); } INTERRUPTIONS.store(0, Ordering::Relaxed); *ADMISSION.lock() = Admission::neuve(); cle::neuf(); comptes::neuf(); fichiers::neuf(); journal::neuf(); }\npub(crate) fn garde_comptes() -> bool { ADMISSION.lock().comptes().is_some() }\n",
    "cle.rs": "pub(super) fn neuf() { *CLE.lock() = Cle { presente: None, branchements: 0, tour: Tour::Libre, demande: Vec::new(), reponse: Vec::new() }; }\n",
    "comptes.rs": "pub(super) fn neuf() { *COMPTES.lock() = Comptes { image: Vec::new(), entree: Vec::new(), de: 0, sortie: Vec::new(), ecriture: Ecriture::Aucune, ouverture: 0, presente: false }; }\n",
    "fichiers.rs": "pub(super) fn neuf() { *BOITE.lock() = Boite { pages: 0, de: (0, 0), ouverture: 0, etat: Etat::Repos, ecrire: false, liste: Vec::new(), octets: Vec::new() }; }\n",
    "journal.rs": "pub(super) fn neuf() { LONGUEUR.store(0, Ordering::Relaxed); }\n",
}
for f, t in AJOUTS.items():
    with (arbre / U / f).open("a") as s:
        s.write(t)

shutil.rmtree(a.dest / "src", ignore_errors=True)
shutil.copytree(ici / "src", a.dest / "src")
shutil.copyfile(ici / "modele.toml", a.dest / "Cargo.toml")
shutil.copyfile(ici / "build.rs.modele", a.dest / "build.rs")
print("banc assemblé :", a.dest)
