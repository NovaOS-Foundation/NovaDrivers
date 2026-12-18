#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Qualification QEMU du banc xHCI L1 (lot 1 de la pile USB v0.26.0).

Usage : qualifier.py IMAGE SORTIE_NEUVE [PROFIL]...
Sous le verrou QEMU commun : copie unique du magasin OVMF 5M inactif,
contrôle PK/KEK/db/dbx avant et après chaque démarrage, image en lecture
seule (copie privée par démarrage), lecture des lignes NVXHCI1 sur COM1.
Profils = scénarios Q1-Q3 du plan de CONCEPTION.md.
"""
import hashlib
import io
import json
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tarfile
import time
from datetime import datetime, timezone
from pathlib import Path

RACINE = Path("/Volumes/StudioProjects/OS-Foundation")
VERROU = RACINE / "OS-worktrees/.qualification-utilitaires-exclusive.lock"
CODE = Path("/usr/local/opt/qemu/share/qemu/edk2-x86_64-secure-code.fd")
CODE_SHA = "32807682a9e5c0e2d192ecb6077941d4be8bcfa6b9cd6e60830c3a9f48c0555a"
ARCHIVE = RACINE / "repos/NovaOS/novaOS/docs/validation/diagnostic-uefi-5m/supports.tar.gz"
ARCHIVE_SHA = "89a08e1980ebd69c2e55f8cc7aa6d6e123b1a8ce927f7dc6fbfc37f44daf3a8c"
INACTIF_SHA = "8c09b326b45951f539619b4d0f33e5e8fdbafa1cca9b173468f9df7e4a7725e0"
BASES = {"PK", "KEK", "db", "dbx"}
ADMISES = {"Boot0000", "Boot0001", "Boot0002", "Boot0003", "Boot0004", "Boot0005", "BootOrder", "Key0000",
           "Key0001", "ConIn", "ConOut", "ErrOut", "Lang", "PlatformLang", "Timeout", "MTC",
           "MemoryTypeInformation", "VarErrorFlag", "InitialAttemptOrder"} | {f"Attempt {i}" for i in range(1, 9)}
EXCEPTIONS = {"certdb": "04000000", "VendorKeysNv": "01"}
MACHINE = ["-machine", "q35,smm=on", "-smp", "2", "-m", "1024"]

# Chaque profil : périphériques sur qemu-xhci (bus xhci.0) et attendus.
# La clé de démarrage est toujours présente. qemu-xhci expose les ports
# USB 3 en 1..4 et USB 2 en 5..8 ; usb-storage s'y attache en SuperSpeed,
# les HID sur un port USB 2.
SS, HS = "SS 5G", "HS 480M"
PROFILS = {
    # Q1 : reprise, reset, anneaux (300 No Op), énumération de la clé seule.
    "q1-cle": {"dev": [], "attendus": [("08/06/50", SS)]},
    # Q2 : clé + clavier HID + tablette (qemu-xhci les annonce en high speed).
    "q2-hid": {"dev": [["-device", "usb-kbd,bus=xhci.0"], ["-device", "usb-tablet,bus=xhci.0"]],
               "attendus": [("08/06/50", SS), ("03/01/01", HS), ("03/00/00", HS)]},
    # Q3 : deux supports de masse, deux slots distincts.
    "q3-deux-cles": {"dev": [["-drive", "if=none,id=d2,format=raw,readonly=on,file={vide}"],
                             ["-device", "usb-storage,bus=xhci.0,drive=d2"]],
                     "attendus": [("08/06/50", SS), ("08/06/50", SS)]},
}


def h(b):
    return hashlib.sha256(b).hexdigest()


def journal(sortie, *a):
    ligne = datetime.now(timezone.utc).isoformat(timespec="seconds") + " " + " ".join(map(str, a))
    print(ligne, flush=True)
    with open(sortie / "journal.txt", "a") as f:
        f.write(ligne + "\n")


def variables(raw):
    fv = struct.unpack_from("<H", raw, 0x30)[0]
    taille = struct.unpack_from("<I", raw, fv + 16)[0]
    pos, fin = fv + 28, fv + taille
    vus = {}
    while pos + 60 <= fin and raw[pos:pos + 2] == b"\xaa\x55":
        etat = raw[pos + 2]
        n, t = struct.unpack_from("<II", raw, pos + 36)
        nom = raw[pos + 60:pos + 58 + n].decode("utf-16le")
        if etat == 0x3f:
            cle = (nom, raw[pos + 44:pos + 60])
            if cle in vus:
                raise ValueError("Variable active dupliquée " + nom)
            vus[cle] = (raw[pos:pos + 40] + raw[pos + 44:pos + 60 + n], raw[pos + 60 + n:pos + 60 + n + t])
        elif nom in BASES:
            raise ValueError("Changement d'état d'une base de confiance " + nom)
        pos = (pos + 60 + n + t + 3) & ~3
    return vus


def controler_magasin(avant, apres):
    a, b = variables(avant), variables(apres)
    for cle in set(a) | set(b):
        if cle[0] in BASES and a.get(cle) != b.get(cle):
            raise ValueError("Base de confiance modifiée : " + cle[0])
    ecarts = []
    for cle in set(a) | set(b):
        if a.get(cle) == b.get(cle):
            continue
        nom = cle[0]
        if nom in EXCEPTIONS:
            if b.get(cle, (0, b""))[1].hex() != EXCEPTIONS[nom]:
                raise ValueError("Valeur hors accord : " + nom)
        elif nom not in ADMISES:
            raise ValueError("Variable hors accord : " + nom)
        ecarts.append(nom)
    return sorted(ecarts), {n: h(d) for (n, _), (_, d) in b.items() if n in BASES}


def analyser(serie, attendus):
    """Verdict depuis les lignes NVXHCI1 de COM1."""
    lignes = [l.strip() for l in serie.splitlines() if l.startswith("NVXHCI1 ")]
    champs = lambda l: dict(re.findall(r'(\w+)=("[^"]*"|\S+)', l))
    v = [champs(l) for l in lignes if l.startswith("NVXHCI1 verdict=")]
    periphs = [champs(l) for l in lignes if l.startswith("NVXHCI1 periph ") and "erreur=" not in l]
    trouves = sorted((p["classe"], p["vitesse"].strip('"')) for p in periphs)
    manque = sorted(attendus)
    for t in trouves:
        if t in manque:
            manque.remove(t)
    ok = (len(v) == 1 and v[0]["verdict"] == "OK" and not manque
          and any(l.startswith("NVXHCI1 noop ok=300/300") for l in lignes)
          and all(p["etat_slot"] == "3" for p in periphs))
    return {"verdict": "OK" if ok else "ECHEC", "verdict_banc": v[0] if v else None,
            "peripheriques": trouves, "manquants": manque, "lignes": len(lignes)}


def demarrer(sortie, profil, image, magasin):
    d = sortie / profil
    d.mkdir(mode=0o700)
    copie = d / "cle.img"
    shutil.copyfile(image, copie)
    os.chmod(copie, 0o400)
    vide = d / "vide.img"
    with open(vide, "wb") as f:
        f.truncate(16 << 20)
    os.chmod(vide, 0o400)
    avant = magasin.read_bytes()
    variables(avant)
    extra = [a.replace("{vide}", str(vide)) for x in PROFILS[profil]["dev"] for a in x]
    cmd = ["qemu-system-x86_64", "-name", "NovaOS-xHCI-L1", "-accel", "tcg", *MACHINE,
           "-global", "driver=cfi.pflash01,property=secure,value=on",
           "-drive", f"if=pflash,unit=0,format=raw,readonly=on,file={CODE}",
           "-drive", f"if=pflash,unit=1,format=raw,file={magasin}",
           "-device", "qemu-xhci,id=xhci,p2=4,p3=4",
           "-drive", f"if=none,id=cle,format=raw,readonly=on,file={copie}",
           "-device", "usb-storage,bus=xhci.0,drive=cle,bootindex=1", *extra,
           "-nic", "none", "-no-reboot", "-display", "none", "-vga", "std", "-monitor", "none",
           "-serial", f"file:{d / 'serie.log'}"]
    (d / "commande.json").write_text(json.dumps(cmd, indent=1))
    journal(sortie, profil, "démarrage")
    t0 = time.time()
    p = subprocess.Popen(cmd, stdout=open(d / "qemu.out", "wb"), stderr=subprocess.STDOUT)
    res = {"profil": profil}
    try:
        res["arret"] = p.wait(timeout=600)
    except subprocess.TimeoutExpired:
        p.kill()
        p.wait()
        res["arret"] = "tué"
    res["duree_s"] = round(time.time() - t0)
    apres = magasin.read_bytes()
    res["magasin"] = {"avant": h(avant), "apres": h(apres)}
    res["magasin"]["ecarts"], res["magasin"]["bases"] = controler_magasin(avant, apres)
    res["cle_intacte"] = h(copie.read_bytes()) == h(image.read_bytes())
    serie = (d / "serie.log").read_bytes().decode("utf-8", "replace") if (d / "serie.log").exists() else ""
    res.update(analyser(serie, PROFILS[profil]["attendus"]))
    if res["arret"] != 0 or not res["cle_intacte"]:
        res["verdict"] = "ECHEC"
    copie.unlink()
    vide.unlink()
    journal(sortie, profil, res["verdict"], res["peripheriques"], "arrêt", res["arret"], res["duree_s"], "s")
    return res


def main():
    image, sortie = Path(sys.argv[1]).resolve(), Path(sys.argv[2])
    profils = sys.argv[3:] or list(PROFILS)
    sortie.mkdir(mode=0o700)
    if os.statvfs(sortie).f_bavail * os.statvfs(sortie).f_frsize < 30 << 30:
        sys.exit("Moins de 30 Gio libres")
    if h(CODE.read_bytes()) != CODE_SHA or h(ARCHIVE.read_bytes()) != ARCHIVE_SHA:
        sys.exit("Originaux OVMF différents")
    proprietaire = {"proprietaire": "claude-usb-xhci-l1", "pid": os.getpid(), "hote": socket.gethostname(),
                    "commande": " ".join(sys.argv)[:300], "acquisition_utc": datetime.now(timezone.utc).isoformat()}
    while True:
        try:
            os.mkdir(VERROU)
            break
        except FileExistsError:
            journal(sortie, "attente du verrou QEMU commun")
            time.sleep(15)
    (VERROU / "owner.json").write_text(json.dumps(proprietaire))
    journal(sortie, "verrou acquis")
    resultat = {"image": h(image.read_bytes()), "code": CODE_SHA, "magasin_original": INACTIF_SHA,
                "qemu": subprocess.run(["qemu-system-x86_64", "--version"], capture_output=True, text=True).stdout.split("\n")[0],
                "profils": []}
    magasin = sortie / "inactif" / "admission.fd"
    try:
        with tarfile.open(fileobj=io.BytesIO(ARCHIVE.read_bytes()), mode="r:gz") as t:
            ref = t.extractfile("inactif.fd").read()
        if h(ref) != INACTIF_SHA:
            raise SystemExit("Original 5M inactif différent")
        magasin.parent.mkdir(mode=0o700)
        magasin.write_bytes(ref)
        journal(sortie, "copie unique du magasin inactif créée")
        for profil in profils:
            resultat["profils"].append(demarrer(sortie, profil, image, magasin))
    finally:
        if magasin.exists():
            resultat["magasin_final"] = h(magasin.read_bytes())
            magasin.unlink()
            magasin.parent.rmdir()
            journal(sortie, "copie du magasin retirée")
        resultat["originaux_apres"] = {"code": h(CODE.read_bytes()) == CODE_SHA,
                                       "archive": h(ARCHIVE.read_bytes()) == ARCHIVE_SHA}
        if json.loads((VERROU / "owner.json").read_text()) == proprietaire:
            (VERROU / "owner.json").unlink()
            VERROU.rmdir()
            journal(sortie, "verrou libéré")
        else:
            journal(sortie, "verrou modifié par un tiers : non retiré")
        resultat["verdict"] = "OK" if resultat["profils"] and all(p["verdict"] == "OK" for p in resultat["profils"]) else "ECHEC"
        (sortie / "resultat.json").write_text(json.dumps(resultat, indent=1, ensure_ascii=False))
    print(json.dumps({k: v for k, v in resultat.items() if k != "profils"}, ensure_ascii=False))


if __name__ == "__main__":
    main()
