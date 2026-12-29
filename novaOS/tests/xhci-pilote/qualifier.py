#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Qualification QEMU du pilote xHCI hors du noyau (v0.26.0, lot 3).

Usage : qualifier.py --image ISO --code OVMF_CODE --vars OVMF_VARS --sortie DOSSIER_NEUF
                     [--verrou DOSSIER] [SCENARIO]...

L'ISO est celle du noyau construit avec `pile-usb-hostile`, scénario
`usb-pile-test`. La machine a une unité VT-d : le contrôleur n'atteint que les
pages accordées au pilote. Les scénarios `h` donnent au pilote le rôle d'un
programme pris en main ; il doit être arrêté, puis remplacé.
"""
import re
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "xhci-banc" / "outils"))
import qualifier as banc  # noqa: E402
from qualifier import Echec  # noqa: E402


class Machine(banc.Machine):
    controleur = "qemu-xhci,id=xhci,p2=4,p3=4"

    def commande(self, a, nom, dossier, q, s, extra):
        return ["qemu-system-x86_64", "-name", f"NovaOS-USB-{nom}", "-accel", "tcg", "-cpu", "max", "-m", "512", "-smp", "2",
                "-machine", "q35,kernel-irqchip=split", "-device", "intel-iommu,intremap=on,aw-bits=48,caching-mode=off",
                "-drive", f"if=pflash,unit=0,format=raw,readonly=on,file={a.code}",
                "-drive", f"if=pflash,unit=1,format=raw,file={dossier / 'vars.fd'}",
                "-drive", f"if=none,id=cd,media=cdrom,readonly=on,format=raw,file={dossier / 'cle.img'}", "-device", "ide-cd,drive=cd,bootindex=1",
                "-blockdev", f"driver=raw,node-name=d0,read-only=on,file.driver=file,file.filename={dossier / 'disque.img'}",
                "-device", getattr(SCENARIOS[nom], "controleur", self.controleur), *extra,
                "-audiodev", "none,id=muet", "-nic", "none", "-no-reboot", "-display", "none", "-vga", "std", "-monitor", "none",
                "-chardev", f"socket,id=com1,path={s},server=on,wait=on,logfile={dossier / 'serie.log'}", "-serial", "chardev:com1",
                "-qmp", f"unix:{q},server=on,wait=on"]

    def premier_clavier(self, id_="k1", port=None):
        self.brancher("usb-kbd", id_, port)
        return self.recopier()

    def code(self):
        """Code affiché et slot du clavier désormais lu."""
        code = re.sub(r"\D", "", self.attendre(r"USB message=Code\((.*), false, 0", 30)[1])
        return code, self.attendre(r"USB accord slot=(\d+) suivi=1")[1]

    def recopier(self):
        code, slot = self.code()
        self.touche(*code)
        self.attendre("USB message=Accepte")
        self.attendre(rf"USB arrivee slot={slot} .*fonction=clavier")
        return slot

    def taper(self, nom, usage):
        self.touche(nom)
        self.attendre(rf"USB frappe touche={usage} modif=00")

    def hostile(self, cas, motif, issue=r"Exit\(\d+\)"):
        """Joue un cas, exige l'arrêt annoncé et un pilote neuf qui marche."""
        k = self.premier_clavier()
        self.ordre(str(cas))
        self.attendre(rf"pilote arrete : {motif}, {issue}", 30)
        self.attendre(r"USB pret")
        # Le clavier est toujours branché : il redevient un inconnu.
        self.recopier()
        self.taper("a", "04")
        return k


def p1_claviers(m):
    """Code du premier clavier, accord pour le second, retour à zéro après retrait."""
    s = m.premier_clavier()
    m.taper("a", "04")
    m.brancher("usb-kbd", "k2")
    m.attendre("message=Question")
    s2 = m.attendre(r"clavier bloque slot=(\d+)")[1]
    m.ordre("a")
    m.attendre("reponse admise=false")  # question à peine affichée
    m.absent("arrivee")
    m.ordre("a")
    m.attendre(rf"arrivee slot={s2} .*fonction=clavier")
    m.debrancher("k2")
    m.attendre(rf"depart slot={s2}")
    m.debrancher("k1")
    m.attendre(rf"depart slot={s}")
    m.premier_clavier()


def p2_code_faux(m):
    """Trois codes faux écartent le clavier."""
    m.brancher("usb-kbd", "k1")
    code, slot = m.code()
    faux = "1" if code != "111111" else "2"
    m.touche(*faux * 6)
    m.attendre(r"message=Code\(.*, true, 0")
    m.touche(*faux * 12)
    m.attendre("message=Refuse")
    m.attendre(rf"depart slot={slot}")
    m.absent("arrivee|message|frappe")
    # Rebranché, il a droit à un nouveau code.
    m.debrancher("k1")
    m.premier_clavier()


def p3_inconnus(m):
    """Tablette, souris, son, réseau et carte à puce refusés ; disque bloqué, jamais ouvert."""
    for pilote, k in (("usb-tablet", {}), ("usb-mouse", {}), ("usb-audio", {"audiodev": "muet"}), ("usb-net", {}), ("usb-ccid", {}),
                      ("usb-storage", {"drive": "d0"})):
        m.brancher(pilote, "x", **k)
        m.attendre(r"USB support bloque" if pilote == "usb-storage" else r"USB (refuse|echec) port=\d+")
        m.absent("arrivee", 0.7)
        m.debrancher("x")


def p4_hubs(m):
    """Clavier derrière deux hubs, puis retrait de toute la branche."""
    m.brancher("usb-hub", "h1", "3")
    h1 = m.attendre(r"arrivee slot=(\d+) .*fonction=hub")[1]
    m.brancher("usb-hub", "h2", "3.2")
    h2 = m.attendre(r"arrivee slot=(\d+) .*fonction=hub")[1]
    k = m.premier_clavier("k1", "3.2.1")
    m.taper("b", "05")
    m.debrancher("h1")
    vus = {m.attendre(r"depart slot=(\d+)")[1] for _ in range(3)}
    if vus != {h1, h2, k}:
        raise Echec(f"départs {vus}")


def p9_hub_plein(m):
    """Vingt-deux claviers derrière trois hubs, trois codes faux : le pilote reste en marche."""
    for id_, port in (("h1", "3"), ("h2", "3.1"), ("h3", "3.2")):
        m.brancher("usb-hub", id_, port)
        m.attendre(r"arrivee slot=(\d+) .*fonction=hub")
    ports = [f"3.{n}" for n in range(3, 9)] + [f"3.{h}.{n}" for h in (1, 2) for n in range(1, 9)]
    m.brancher("usb-kbd", "k0", ports[0])
    code, _ = m.code()
    for n, port in enumerate(ports[1:], 1):
        m.brancher("usb-kbd", f"k{n}", port)
        m.attendre(r"USB accord slot=(\d+) suivi=1", 30)
    faux = "1" if code != "111111" else "2"
    m.touche(*faux * 6)
    m.attendre(r"message=Code\(.*, true, 0")
    m.touche(*faux * 12)
    # Le code repart de zéro : chaque clavier est éprouvé de nouveau, tous d'un coup.
    m.code()
    m.absent("sourd|Refus|USB pret", 5)


def p5_vagues(m):
    """Trente branchements et retraits : aucun slot ni page perdus."""
    m.premier_clavier()
    for i in range(30):
        m.brancher("usb-kbd", "x")
        s = m.attendre(r"clavier bloque slot=(\d+)")[1]
        if i % 3 == 0:
            time.sleep(1.1)  # le temps de lire la question
            m.ordre("a")
            m.attendre(rf"arrivee slot={s}")
        m.debrancher("x")
        m.attendre(rf"depart slot={s}")


def p6_verrou(m):
    """Session verrouillée : rien de nouveau, le clavier admis reste utilisable."""
    k = m.premier_clavier()
    m.ordre("v")
    m.attendre("verrou=1")
    m.brancher("usb-storage", "s1", drive="d0")
    m.taper("c", "06")
    # Après les touches : QEMU les donnerait au dernier clavier branché.
    m.brancher("usb-kbd", "k2")
    m.absent("arrivee|bloque|refuse|echec")
    m.ordre("d")
    m.attendre("verrou=0")
    m.attendre("clavier bloque")


def p8_deux_claviers(m):
    """Un premier clavier que personne ne touche ne prend pas le code du second."""
    m.brancher("usb-kbd", "k1")
    code, _ = m.code()
    m.brancher("usb-kbd", "k2")
    s2 = m.attendre(r"USB accord slot=(\d+) suivi=1")[1]
    m.touche(*code)  # QEMU donne les touches au dernier branché
    m.attendre(rf"arrivee slot={s2} .*fonction=clavier")
    m.taper("a", "04")
    time.sleep(1.2)
    m.ordre("r")
    m.attendre("message=Refuse")
    m.attendre("reponse admise=true")


def p7_interruption(m):
    """Contrôleur à message unique : interruption remappée et reçue."""
    m.exiger("interruption=true")
    p1_claviers(m)


p7_interruption.controleur = "nec-usb-xhci,id=xhci,p2=4,p3=4,msi=on,msix=off"


def h1_adresse(m):
    """Adresse non accordée dans un registre : refusée, pilote arrêté."""
    m.hostile(1, "acces interdit")
    m.exiger("refuse au pilote .*valeur=100000")


def h2_lecture(m):
    """Lecture d'un registre hors liste."""
    m.hostile(2, "acces interdit")


def h3_ecriture(m):
    """Écriture du registre d'espacement des interruptions, réservé au noyau."""
    m.hostile(3, "acces interdit")


def h4_dma(m):
    """Adresse interdite cachée dans un anneau : VT-d arrête la carte."""
    m.hostile(4, "acces memoire interdit de la carte")
    m.exiger("sans_refus_vtd=false")


def h5_muet(m):
    """Boucle sans fin."""
    m.hostile(5, "pilote muet", r"Exit\(125\)")


def h6_plantage(m):
    """Faute mémoire du pilote."""
    m.hostile(6, "pilote termine", "Fault.*")


def h7_memoire(m):
    """Demande de mémoire sans fin, trois fois : la réserve de tables ne grossit pas."""
    m.reserve = 2  # tables gardées par le noyau dès la première des trois
    for _ in range(3):
        m.hostile(7, "acces interdit")
        m.debrancher("k1")
        m.attendre(r"depart slot=\d+")


def h8_tampon(m):
    """Page partagée avec la carte passée comme tampon d'un appel : refusée."""
    m.hostile(8, "pilote termine", r"Exit\(88\)")


def h9_frappes(m):
    """Le pilote tape au nom d'un clavier que personne n'a accepté : rien ne sort."""
    m.premier_clavier()
    m.ordre("9")
    m.absent("frappe|message")
    m.taper("a", "04")


def h10_abandon(m):
    """Un pilote qui tombe sans cesse n'est pas relancé sans fin."""
    for _ in range(4):
        m.ordre("2")
        m.attendre("pilote arrete : acces interdit")
        time.sleep(1)
    m.attendre(r"banc termine relances=3 pages_perdues=0")
    m.fini = True
    m.qmp("quit")


SCENARIOS = {f.__name__.replace("_", "-"): f for f in (
    p1_claviers, p2_code_faux, p3_inconnus, p4_hubs, p9_hub_plein, p5_vagues, p6_verrou, p7_interruption, p8_deux_claviers,
    h1_adresse, h2_lecture, h3_ecriture, h4_dma, h5_muet, h6_plantage, h7_memoire, h8_tampon, h9_frappes, h10_abandon)}


def dialoguer(m, nom):
    m.attendre(r"USB pret", 90)  # cycle à blanc
    m.attendre(r"USB pret")
    SCENARIOS[nom](m)
    if getattr(m, "fini", False):
        return {}
    m.ordre("s")
    b = m.attendre(r"bilan hors_anneau=(\d+) orphelins=\d+ inconnus=(\d+) perdus=(\d+)")
    if (b[1], b[2], b[3]) != ("0", "0", "0"):
        raise Echec(b[0])
    m.ordre("q")
    m.attendre(r"USB 0010 rendu : arrete=true bus_coupe=true .*sans_refus_vtd=true")
    f = m.attendre(r"banc termine .*pages_perdues=(\d+)")
    if int(f[1]) > getattr(m, "reserve", 0):
        raise Echec(f[0])
    m.qmp("quit")  # le noyau est arrêté sur place
    return {"detail": b[0]}


if __name__ == "__main__":
    banc.main(__doc__, SCENARIOS, Machine, dialoguer, r"^(USB|GARDE|NovaOS|PROC)")
