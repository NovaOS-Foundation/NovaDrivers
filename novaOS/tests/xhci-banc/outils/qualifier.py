#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Qualification QEMU du banc xHCI, lots 1 et 2 de la pile USB v0.26.0.

Usage : qualifier.py --image IMG --code OVMF_CODE --vars OVMF_VARS --sortie DOSSIER_NEUF
                     [--verrou DOSSIER] [SCENARIO]...

Chaque scénario démarre sa propre machine, avec une copie privée de la clé et
du magasin OVMF, branche et débranche des appareils par QMP pendant des
transferts, et lit les lignes NVXHCI de COM1. Les scénarios tournent ensemble.
Sur le Mac du projet, --verrou est obligatoire (verrou QEMU commun).
"""
import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

CHIFFRES = {str(i): str(i) for i in range(10)}
DELAI = 20


class Echec(Exception):
    pass


class Machine:
    def __init__(self, a, nom, dossier, extra=()):
        self.d = dossier
        dossier.mkdir()
        for src, dst in ((a.image, "cle.img"), (a.vars, "vars.fd")):
            shutil.copyfile(src, dossier / dst)
        with open(dossier / "disque.img", "wb") as f:
            f.truncate(16 << 20)
        self.empreinte = empreinte(dossier / "cle.img")
        q, s = dossier / "qmp", dossier / "com1"
        cmd = self.commande(a, nom, dossier, q, s, extra)
        (dossier / "commande.json").write_text(json.dumps(cmd, indent=1))
        self.p = subprocess.Popen(cmd, stdout=open(dossier / "qemu.out", "wb"), stderr=subprocess.STDOUT)
        self.com1 = joindre(s)
        self.lignes, self.lu, self.cv = [], 0, threading.Condition()
        threading.Thread(target=self._lire, daemon=True).start()
        self.qmp_s = joindre(q)
        self.qmp_f = self.qmp_s.makefile("r")
        self.supprimes = set()
        self.qmp_f.readline()
        self.qmp("qmp_capabilities")

    def commande(self, a, nom, dossier, q, s, extra):
        disques = []
        for i in range(3):
            disques += ["-blockdev", f"driver=raw,node-name=d{i},read-only=on,file.driver=file,file.filename={dossier / 'disque.img'}"]
        return ["qemu-system-x86_64", "-name", f"NovaOS-xHCI-{nom}", "-accel", "tcg", "-machine", "q35", "-m", "256", "-smp", "1",
               "-drive", f"if=pflash,unit=0,format=raw,readonly=on,file={a.code}",
               "-drive", f"if=pflash,unit=1,format=raw,file={dossier / 'vars.fd'}",
               "-device", "qemu-xhci,id=xhci,p2=4,p3=4",
               "-drive", f"if=none,id=cle,format=raw,readonly=on,file={dossier / 'cle.img'}",
               "-device", "usb-storage,id=cle,bus=xhci.0,drive=cle,bootindex=1", *disques, *extra,
               "-audiodev", "none,id=muet", "-nic", "none", "-no-reboot", "-display", "none", "-vga", "std", "-monitor", "none",
               "-chardev", f"socket,id=com1,path={s},server=on,wait=on,logfile={dossier / 'serie.log'}", "-serial", "chardev:com1",
               "-qmp", f"unix:{q},server=on,wait=on"]

    def _lire(self):
        reste = b""
        while b := self.com1.recv(4096):
            *l, reste = (reste + b).split(b"\n")
            with self.cv:
                self.lignes += [x.decode("utf-8", "replace").strip() for x in l]
                self.cv.notify_all()

    def qmp(self, cmd, **args):
        self.qmp_s.sendall(json.dumps({"execute": cmd, "arguments": args}).encode() + b"\n")
        while True:
            r = json.loads(self.qmp_f.readline())
            if r.get("event") == "DEVICE_DELETED" and "device" in r["data"]:
                self.supprimes.add(r["data"]["device"])
            if "error" in r:
                raise Echec(f"QMP {cmd} {args} : {r['error']['desc']}")
            if "return" in r:
                return r["return"]

    def attendre(self, motif, delai=DELAI):
        """Prochaine ligne contenant le motif, après la dernière rendue."""
        fin = time.time() + delai
        with self.cv:
            while True:
                for i in range(self.lu, len(self.lignes)):
                    if m := re.search(motif, self.lignes[i]):
                        self.lu = i + 1
                        return m
                if (reste := fin - time.time()) <= 0:
                    raise Echec(f"attendu : {motif}")
                self.cv.wait(reste)

    def exiger(self, motif):
        """Ligne déjà reçue ou à venir, sans déplacer la lecture."""
        lu, self.lu = self.lu, 0
        try:
            return self.attendre(motif)
        finally:
            self.lu = lu

    def absent(self, motif, duree=1.5):
        try:
            self.attendre(motif, duree)
        except Echec:
            return
        raise Echec(f"non attendu : {motif}")

    def ordre(self, o):
        self.com1.sendall(o.encode())

    def brancher(self, pilote, id_, port=None, **k):
        self.qmp("device_add", driver=pilote, id=id_, bus="xhci.0", **({"port": port} if port else {}), **k)

    def debrancher(self, id_):
        self.qmp("device_del", id=id_)
        for _ in range(100):
            if id_ in self.supprimes:
                self.supprimes.discard(id_)
                return
            time.sleep(0.05)
            self.qmp("query-status")
        raise Echec(f"{id_} non retiré par QEMU")

    def touche(self, *noms):
        for n in noms:
            self.qmp("send-key", keys=[{"type": "qcode", "data": n}], **{"hold-time": 60})
            time.sleep(0.2)

    def premier_clavier(self, id_="k1", port=None):
        """Branche un clavier et réussit l'épreuve ; rend son slot."""
        self.brancher("usb-kbd", id_, port)
        code = self.attendre(r"NVXHCI2 code slot=(\d+) chiffres=(\d{6})")
        self.touche(*code[2])
        self.attendre(rf"epreuve slot={code[1]} etape=Reussie")
        self.attendre(rf"arrivee slot={code[1]} .*fonction=clavier")
        return code[1]


def joindre(chemin):
    s = socket.socket(socket.AF_UNIX)
    for _ in range(100):
        try:
            s.connect(str(chemin))
            return s
        except OSError:
            time.sleep(0.1)
    raise Echec(f"{chemin.name} injoignable")


def empreinte(p):
    return hashlib.sha256(Path(p).read_bytes()).hexdigest()


# --- Scénarios -------------------------------------------------------------------

def q0_lot1(m):
    """Lot 1 rejoué au démarrage, puis clé lue en boucle par la seconde incarnation."""
    time.sleep(2)


def q1_claviers(m):
    """Épreuve du premier clavier, accord pour le second, retour à zéro après retrait."""
    s = m.premier_clavier()
    m.touche("a")
    m.attendre(rf"rapport slot={s} touches=040000")
    m.brancher("usb-kbd", "k2")
    s2 = m.attendre(r"demande slot=(\d+)")[1]
    m.absent("arrivee")
    m.ordre("a")
    m.attendre(rf"arrivee slot={s2} .*fonction=clavier")
    m.debrancher("k2")
    m.attendre(rf"depart slot={s2}")
    m.brancher("usb-kbd", "k2")
    m.attendre(r"demande slot=\d+")
    m.debrancher("k1")
    m.attendre(rf"depart slot={s}")
    m.attendre(r"NVXHCI2 code slot=\d+")  # plus aucun clavier autorisé : épreuve


def q2_code_faux(m):
    """Trois codes faux écartent le clavier jusqu'à son prochain branchement."""
    m.brancher("usb-kbd", "k1")
    code = m.attendre(r"NVXHCI2 code slot=(\d+) chiffres=(\d{6})")
    faux = "1" if code[2] != "111111" else "2"
    for etape in ("Recommencer", "Recommencer", "Echouee"):
        m.touche(*faux * 6)
        m.attendre(rf"etape={etape}")
    m.attendre(rf"depart slot={code[1]}")
    m.absent("arrivee|epreuve_requise")
    m.debrancher("k1")
    m.premier_clavier()


def q3_inconnus(m):
    """Appareils non pris en charge : refusés, jamais configurés."""
    for pilote, classe, k in (("usb-tablet", "03/00/00", {}), ("usb-mouse", "03/01/02", {}), ("usb-audio", "01/01/", {"audiodev": "muet"}),
                              ("usb-net", "", {}), ("usb-ccid", "0b/", {})):
        m.brancher(pilote, "x", **k)
        # Un refus vient de la politique, ou de la lecture des descripteurs.
        m.attendre(rf"refus port=\d+ .*classe={classe}|echec port=\d+")
        m.absent("arrivee")
        m.debrancher("x")


def q4_hubs(m):
    """Hubs en cascade, transferts derrière eux, retrait de la branche en plein vol."""
    m.brancher("usb-hub", "h1", "3")
    h1 = m.attendre(r"arrivee slot=(\d+) .*fonction=hub")[1]
    m.brancher("usb-hub", "h2", "3.2")
    h2 = m.attendre(r"arrivee slot=(\d+) .*fonction=hub")[1]
    m.brancher("usb-storage", "s1", "3.2.3", drive="d0")
    s1 = m.attendre(r"arrivee slot=(\d+) .*classe=08/06/50")[1]
    k = m.premier_clavier("k1", "3.4")
    m.touche("b")
    m.attendre(rf"rapport slot={k} touches=050000")
    time.sleep(1)
    m.debrancher("s1")
    m.attendre(rf"depart slot={s1}")
    blocs = m.attendre(rf"support slot={s1} fin=Deconnecte .*blocs=(\d+)")[1]
    if int(blocs) == 0:
        raise Echec("aucun bloc lu derrière les hubs")
    m.brancher("usb-storage", "s1", "3.2.1", drive="d0")
    s1 = m.attendre(r"arrivee slot=(\d+) .*classe=08/06/50")[1]
    time.sleep(0.5)
    m.debrancher("h1")
    vus = [m.attendre(r"depart slot=(\d+)")[1] for _ in range(4)]
    if set(vus) != {h1, h2, s1, k} or vus[-1] != h1 or vus.index(s1) > vus.index(h2):
        raise Echec(f"ordre des départs {vus}")


def q5_vagues(m):
    """Vingt retraits en plein transfert, sur un et deux supports à la fois."""
    for i in range(10):
        m.brancher("usb-storage", "s1", drive="d1")
        a = m.attendre(r"arrivee slot=(\d+) .*classe=08")[1]
        m.brancher("usb-storage", "s2", drive="d2")
        b = m.attendre(r"arrivee slot=(\d+) .*classe=08")[1]
        time.sleep(0.05 * (i % 5))
        m.debrancher("s1")
        m.attendre(rf"depart slot={a}")
        m.debrancher("s2")
        m.attendre(rf"depart slot={b}")


def q6_verrou(m):
    """Session verrouillée : rien de nouveau, le clavier admis reste utilisable."""
    k = m.premier_clavier()
    m.brancher("usb-hub", "h1", "3")
    m.attendre(r"arrivee slot=(\d+) .*fonction=hub")
    m.ordre("v")
    m.attendre("verrouillee")
    m.brancher("usb-storage", "s1", drive="d0")
    m.brancher("usb-storage", "s2", "3.1", drive="d1")
    m.absent("arrivee|demande|refus|echec")
    # QEMU donne les touches au dernier clavier configuré : toujours k1.
    m.touche("c")
    m.attendre(rf"rapport slot={k} touches=060000")
    m.ordre("d")
    m.attendre(r"arrivee slot=\d+ .*classe=08")
    m.attendre(r"arrivee slot=\d+ .*classe=08")


SCENARIOS = {f.__name__.replace("_", "-", 1).replace("_", "-"): f for f in (q0_lot1, q1_claviers, q2_code_faux, q3_inconnus, q4_hubs, q5_vagues, q6_verrou)}


def dialoguer(m, nom):
    m.attendre(r"NVXHCI1 verdict=OK", 120)
    m.attendre(r"NVXHCI2 pret")
    m.attendre(r"arrivee slot=\d+ .*classe=08/06/50")  # la clé de démarrage
    SCENARIOS[nom](m)
    m.ordre("q")
    v = m.attendre(r"NVXHCI2 verdict=(\w+) panne=(\S+) octets=(\d+) (.*)")
    if v[1] != "OK" or int(v[3]) == 0:
        raise Echec(v[0])
    return {"octets": int(v[3]), "detail": v[4]}


def jouer(a, nom, scenarios, machine, dialogue, garder):
    t0, m, res = time.time(), None, {"scenario": nom, "but": scenarios[nom].__doc__.strip()}
    try:
        m = machine(a, nom, a.sortie / nom)
        res.update(dialogue(m, nom))
        if m.p.wait(30) != 0:
            raise Echec("sortie de QEMU")
        if empreinte(m.d / "cle.img") != m.empreinte:
            raise Echec("image modifiée")
        res["verdict"] = "OK"
    except (Echec, subprocess.TimeoutExpired, OSError, ValueError) as e:
        res.update(verdict="ECHEC", raison=str(e))
    finally:
        if m:
            if m.p.poll() is None:
                m.p.kill()
                m.p.wait()
            for f in ("cle.img", "vars.fd", "disque.img", "qmp", "com1"):
                (m.d / f).unlink(missing_ok=True)
            (m.d / "serie.txt").write_text("\n".join(l for l in m.lignes if re.search(garder, l)) + "\n")
    res["duree_s"] = round(time.time() - t0)
    print(res["verdict"], nom, res.get("raison", res.get("detail", "")), f"{res['duree_s']} s", flush=True)
    return res


def main(doc=__doc__, scenarios=SCENARIOS, machine=Machine, dialogue=dialoguer, garder="^NVXHCI"):
    p = argparse.ArgumentParser(description=doc, formatter_class=argparse.RawDescriptionHelpFormatter)
    for n in ("image", "code", "vars", "sortie"):
        p.add_argument("--" + n, type=Path, required=True)
    p.add_argument("--verrou", type=Path)
    p.add_argument("scenarios", nargs="*", choices=[[], *scenarios])
    a = p.parse_args()
    if platform.system() == "Darwin" and not a.verrou:
        sys.exit("Sur le Mac du projet, indiquer le verrou QEMU commun (--verrou)")
    a.sortie = a.sortie.resolve()
    a.sortie.mkdir()
    if a.verrou:
        a.verrou.mkdir()  # déjà pris : FileExistsError, rien n'est lancé
    try:
        with ThreadPoolExecutor(max(1, min(4, (os.cpu_count() or 2) - 1))) as ex:
            r = list(ex.map(lambda n: jouer(a, n, scenarios, machine, dialogue, garder), a.scenarios or scenarios))
    finally:
        if a.verrou:
            a.verrou.rmdir()
    ok = all(x["verdict"] == "OK" for x in r)
    v = subprocess.run(["qemu-system-x86_64", "--version"], capture_output=True, text=True).stdout.split("\n")[0]
    (a.sortie / "resultat.json").write_text(json.dumps({
        "verdict": "OK" if ok else "ECHEC", "qemu": v, "image": empreinte(a.image), "code": empreinte(a.code),
        "vars": empreinte(a.vars), "scenarios": r}, indent=1, ensure_ascii=False) + "\n")
    sys.exit(not ok)


if __name__ == "__main__":
    main()
