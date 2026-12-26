#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Qualification QEMU des clés USB (v0.26.1) : accord, dépôt du journal, pannes.

Usage : qualifier.py --image CLE --code OVMF_CODE --vars OVMF_VARS --sortie DOSSIER_NEUF
                     [--verrou DOSSIER] [SCENARIO]...

À lancer depuis l'arbre assemblé. CLE est faite par `boot/novalogs/cle.py` à
partir de l'ISO `usb-pile-test` du noyau `pile-usb-hostile`. La machine démarre
réellement sur cette clé, branchée au contrôleur xHCI que NovaOS prend ensuite.
Après chaque scénario, l'image est comparée secteur par secteur : seul
l'emplacement BOOT annoncé peut avoir changé.
"""
import struct
import subprocess
import sys
import time
import zlib
from pathlib import Path

ICI = Path(__file__).resolve().parent
sys.path[:0] = [str(ICI), str(ICI.parent / "xhci-pilote"), str(ICI.parents[1] / "boot" / "novalogs"),
                str(ICI.parents[1] / "boot" / "diagnostic-5n")]
import importlib.util  # noqa: E402

import faux_usb  # noqa: E402

_s = importlib.util.spec_from_file_location("pilote", ICI.parent / "xhci-pilote" / "qualifier.py")
pilote = importlib.util.module_from_spec(_s)
_s.loader.exec_module(pilote)
banc, Echec = pilote.banc, pilote.Echec
import support  # noqa: E402
from implantation import creer  # noqa: E402
from lecture import CAPACITES, moderne  # noqa: E402

S = 512


class Machine(pilote.Machine):
    """`preparer(image)` modifie la clé avant le démarrage ; `cle` décrit le disque."""

    def __init__(self, a, nom, dossier, extra=()):
        self.nom = nom
        self.f = SCENARIOS[nom]
        super().__init__(a, nom, dossier, extra)

    def commande(self, a, nom, dossier, q, s, extra):
        cle = dossier / "cle.img"
        if prep := getattr(self.f, "preparer", None):
            prep(cle)
        self.avant = cle.read_bytes()
        self.empreinte = None
        c = super().commande(a, nom, dossier, q, s, extra)
        # Démarrage sur la clé, et non plus sur un CD.
        i = c.index(f"if=none,id=cd,media=cdrom,readonly=on,format=raw,file={cle}")
        c[i - 1:i + 3] = ["-blockdev", f"driver=file,node-name=f0,filename={cle}",
                          "-blockdev", f"driver={getattr(self.f, 'format', 'raw')},node-name=cle{getattr(self.f, 'options', '')},file=f0"]
        k = c.index(next(x for x in c if x.startswith(("qemu-xhci", "nec-usb"))))
        c[k + 1:k + 1] = ["-device", f"{getattr(self.f, 'appareil', 'usb-storage')},id=cle,bus=xhci.0,drive=cle,bootindex=1"]
        return c

    def slot_cle(self):
        return self.attendre(r"USB support bloque slot=(\d+)")[1]

    def recopier(self):
        # Une clé attend déjà : la question suit aussitôt le code réussi.
        code, slot = self.code()
        self.touche(*code)
        self.attendre("USB message=(Accepte|QuestionSupport)")
        self.attendre(rf"USB arrivee slot={slot} .*fonction=clavier")
        return slot

    def ouvrir(self):
        """Un clavier admis, puis l'accord pour la clé."""
        s = self.slot_cle()
        self.premier_clavier()
        self.accorder()
        return s

    def accorder(self):
        """Répond oui dès que la question a été affichée assez longtemps."""
        for _ in range(20):
            self.ordre("a")
            if self.attendre(r"reponse admise=(\w+)")[1] == "true":
                return
            time.sleep(0.5)
        raise Echec("aucune question sur la clé")

    def journal(self, n=1, motif=0, vidage=1):
        self.attendre(rf"USB journal slot=\d+ emplacement={n} vidage={vidage} motif={motif}$" if not motif
                      else rf"USB journal slot=\d+ emplacement=0 vidage=0 motif={motif}$", 60)

    def comparer(self, *valides, entame=None):
        """Seuls ces emplacements ont changé ; les valides se relisent."""
        self.avant = verifier(self.avant, (self.d / "cle.img").read_bytes(), valides, entame)


def verifier(avant, apres, valides, entame=None):
    if len(avant) != len(apres):
        raise Echec("taille de l'image modifiée")
    zones = creer()[1]
    permis = set()
    for n in (*valides, *([entame] if entame else [])):
        for o, t in zones[n - 1]:
            permis.update(range(o // S, (o + t) // S))
    for i in range(len(avant) // S):
        if avant[i * S:i * S + S] != apres[i * S:i * S + S] and i not in permis:
            raise Echec(f"secteur {i} modifié hors de l'emplacement")
    for n in valides:
        blocs = {k: apres[o:o + t] for k, (o, t) in zip(CAPACITES, zones[n - 1])}
        _, f = moderne(f"BOOT{n:04d}", blocs)
        if b"NovaOS" not in f["JOURNAL.TXT"]:
            raise Echec("journal sans la bannière")
    if entame:
        (o, t) = zones[entame - 1][4]
        if any(apres[o:o + t]):
            raise Echec("sceau posé sur un dépôt interrompu")
    return apres


def s1_depot(m):
    """Clé de démarrage : accord, dépôt relu par le lecteur officiel, clavier toujours servi."""
    s = m.ouvrir()
    m.journal(1)
    m.exiger(r"message=Journal\(1, true\)")
    m.attendre(rf"depart slot={s}")
    m.comparer(1)
    m.taper("a", "04")
    # Sans nouveau branchement, plus aucun accès.
    m.absent("support|arrivee|QuestionSupport")


def s2_refus(m):
    """Clé refusée, puis clé sans réponse : rien n'est ouvert ni écrit."""
    s = m.slot_cle()
    m.premier_clavier()
    m.absent("support ouvert|arrivee", 3)
    m.ordre("r")
    m.attendre("message=SupportRefuse")
    m.attendre(rf"depart slot={s}")
    m.absent("support|arrivee")
    m.comparer()


def s3_sans_clavier(m):
    """Sans clavier autorisé, un support attend et aucun code ne s'affiche."""
    m.slot_cle()
    m.exiger(r"message=SupportBloque\(1\)")
    m.ordre("a")
    m.attendre("reponse admise=false")
    m.absent("message|arrivee|ouvert")
    m.comparer()


def s4_autre_cle(m):
    """Une autre clé, même acceptée, n'est jamais écrite."""
    m.ouvrir()
    m.journal(1)
    autre = m.d / "disque.img"
    d = bytearray(m.avant)
    d[S + 56] ^= 1  # autre identité, CRC refaits
    refaire_crc(d)
    # L'identité seule change : c'est la même table, bien formée.
    (m.d / "autre.img").write_bytes(d)
    m.qmp("blockdev-add", **{"driver": "raw", "node-name": "x", "file": {"driver": "file", "filename": str(m.d / "autre.img")}})
    m.brancher("usb-storage", "x", drive="x")
    m.accorder()
    m.journal(motif=9)
    if (m.d / "autre.img").read_bytes() != d or any(autre.read_bytes()):
        raise Echec("autre clé modifiée")
    m.comparer(1)


def refaire_crc(d):
    for h in (S, len(d) - S):
        d[h + 56] = d[S + 56]
        d[h + 16:h + 20] = bytes(4)
        struct.pack_into("<I", d, h + 16, zlib.crc32(d[h:h + 92]))


def s5_huit(m):
    """Huit dépôts, un accord chacun, puis plus de place : rien n'est effacé."""
    m.ouvrir()
    m.journal(1)
    for n in range(2, 10):
        m.debrancher("cle")
        m.brancher("usb-storage", "cle", drive="cle")
        m.accorder()
        m.journal(n) if n < 9 else m.journal(motif=12)
    m.comparer(*range(1, 9))


def s6_retraits(m):
    """Clé arrachée pendant l'écriture, plusieurs fois : jamais de sceau, le suivant réussit."""
    m.qmp("object-add", **{"qom-type": "throttle-group", "id": "lent", "limits": {"iops-write": 2}})
    m.qmp("blockdev-add", **{"driver": "throttle", "node-name": "clelente", "throttle-group": "lent", "file": "cle"})
    m.ouvrir()
    m.journal(1)
    m.debrancher("cle")
    m.comparer(1)
    n = 2
    for i in range(4):
        m.brancher("usb-storage", "cle", drive="clelente")
        m.accorder()
        m.attendre("support ouvert")
        avant = (m.d / "cle.img").read_bytes()
        while (m.d / "cle.img").read_bytes() == avant:
            time.sleep(0.02)
        time.sleep(0.4 * i)
        m.debrancher("cle")
        m.attendre(r"message=JournalRefuse\(1\)")
        m.absent("message=Journal", 0.3)
        m.comparer(entame=n)
        n += 1
    m.brancher("usb-storage", "cle", drive="cle")
    m.accorder()
    m.journal(n)
    m.comparer(n)


def s7_protegee(m):
    """Clé protégée en écriture."""
    m.ouvrir()
    m.journal(motif=13)
    m.comparer()


s7_protegee.options = ",read-only=on"


def s8_table(m):
    """Table de partitions abîmée après le démarrage : refusée sans réparation."""
    m.slot_cle()
    m.premier_clavier()
    with open(m.d / "cle.img", "r+b") as f:
        f.seek(len(m.avant) - S + 60)
        f.write(b"\xff")
    m.avant = (m.d / "cle.img").read_bytes()
    time.sleep(1.1)
    m.ordre("a")
    m.journal(motif=8)
    m.comparer()


def s9_verrou(m):
    """Session verrouillée : la clé qui attendait est retirée, puis réexaminée."""
    s = m.slot_cle()
    m.premier_clavier()
    m.ordre("v")
    m.attendre(rf"depart slot={s}")
    m.ordre("a")
    m.attendre("reponse admise=false")
    m.absent("support|arrivee")
    m.ordre("d")
    m.slot_cle()
    m.accorder()
    m.journal(1)
    m.comparer(1)


def s10_faux_accord(m):
    """Pilote hostile : lire le journal du noyau sans accord le fait arrêter."""
    m.slot_cle()
    m.hostile(1, "acces interdit")  # le pilote relancé retrouve la clé, bloquée
    m.exiger("support bloque")
    m.comparer()


def h11_journal(m):
    """Pilote pris en main : il demande le journal sans qu'aucune clé soit ouverte."""
    m.slot_cle()
    m.premier_clavier()
    m.ordre("0")
    m.attendre("pilote arrete : acces interdit")
    m.attendre("USB pret")
    m.recopier()
    m.comparer()


def s11_pas_un_disque(m):
    """Lecteur de CD USB : refusé après INQUIRY."""
    m.ouvrir()
    m.journal(1)
    m.qmp("blockdev-add", **{"driver": "raw", "node-name": "cd1", "read-only": True,
                             "file": {"driver": "file", "filename": str(m.d / "disque.img"), "read-only": True}})
    m.brancher("usb-bot", "b")
    m.qmp("device_add", driver="scsi-cd", id="cd1", bus="b.0", drive="cd1")
    m.qmp("qom-set", path="/machine/peripheral/b", property="attached", value=True)
    m.accorder()
    m.journal(motif=4)
    m.comparer(1)


def s12_secteurs(m):
    """Disque à secteurs de 4096 octets : refusé."""
    m.ouvrir()
    m.journal(1)
    m.qmp("blockdev-add", **{"driver": "raw", "node-name": "d4", "file": {"driver": "file", "filename": str(m.d / "disque.img")}})
    m.brancher("usb-bot", "b")
    m.qmp("device_add", driver="scsi-hd", id="d4", bus="b.0", drive="d4", logical_block_size=4096, physical_block_size=4096)
    m.qmp("qom-set", path="/machine/peripheral/b", property="attached", value=True)
    m.accorder()
    m.journal(motif=6)
    if any((m.d / "disque.img").read_bytes()):
        raise Echec("disque modifié")
    m.comparer(1)



# --- Clés malveillantes -----------------------------------------------------------

def s13_vraie_cle(m):
    """Clé plus grande que l'image, déjà montée par macOS et Windows (mtools)."""
    m.ouvrir()
    m.journal(1)
    m.comparer(1)


def _montee(cle):
    volume = f"{cle}@@{support.LOG * S}"

    def mt(*c, **k):
        subprocess.run(c, check=True, capture_output=True, **k)
    for d in (".fseventsd", ".Spotlight-V100", ".Trashes", "System Volume Information"):
        mt("mmd", "-i", volume, f"::/{d}")
    for f in (".fseventsd/fseventsd-uuid", "._BOOT0001", "BOOT0001/.DS_Store", "System Volume Information/IndexerVolumeGuid"):
        mt("mcopy", "-i", volume, "-", f"::/{f}", input=b"x" * 5000)
    mt("mdel", "-i", volume, "::/._BOOT0001")
    with open(cle, "r+b") as f:
        # Volume resté ouvert : deux marques de FAT32 effacées.
        for copie in range(2):
            f.seek(int(volume.split("@@")[1]) + (support.RES + copie * support.FAT) * S + 7)
            f.write(b"\x03")
        f.truncate(cle.stat().st_size + (256 << 20))


s13_vraie_cle.preparer = _montee


class SansNumero(faux_usb.Cle):
    """État portant le numéro d'une autre commande, à partir de la dixième."""
    def csw(self, b):
        return b if self.etats < 10 else b[:4] + b"\xff" + b[5:]


class ResteFaux(faux_usb.Cle):
    """État qui avoue plus d'octets manquants que demandé."""
    def csw(self, b):
        return b[:8] + b"\xff\xff\xff\xff" + b[12:]


class EtatCourt(faux_usb.Cle):
    def csw(self, b):
        return b[:12]


class Debordement(faux_usb.Cle):
    """Plus d'octets que demandé, comme l'attaque USB2Shell."""
    def donnees(self, op, lba, b):
        return faux_usb.BABBLE if op == 0x28 else b


class Courte(faux_usb.Cle):
    """La moitié du secteur seulement, sans l'avouer."""
    def donnees(self, op, lba, b):
        return b[:-256] if op == 0x28 else b


class Arrets(faux_usb.Cle):
    """Arrêt sur chaque état : une seule reprise, puis abandon."""
    def csw(self, b):
        return faux_usb.STALL


class Muette(faux_usb.Cle):
    def csw(self, b):
        return b if self.etats < 8 else None


class Changeante(faux_usb.Cle):
    """Montre une autre table de partitions à la seconde lecture."""
    def donnees(self, op, lba, b):
        if op == 0x28 and lba == 1 and self.lectures[1] > 1:
            b = b[:80] + b"\x7f" + b[81:]
        return b


class Avoue(faux_usb.Cle):
    """Secteurs complétés de zéros : le reste est avoué dans l'état."""
    def csw(self, b):
        return b[:8] + (struct.pack("<I", 256) if self.etats > 6 else b[8:12]) + b[12:]


def fausse(nom, base=None, **k):
    return type(nom, (base or faux_usb.Cle,), k)


CLAVIER = faux_usb.interface((3, 1, 1), ((0x83, 3, 8, 10),), 1)
FAUSSES = (
    (SansNumero, 3), (ResteFaux, 3), (EtatCourt, 3), (Debordement, 2), (Courte, 3), (Arrets, 2), (Avoue, 3), (Changeante, 8),
    (fausse("Repliee", repli=100000), 8), (fausse("Oublieuse", perdre=1), 16), (fausse("OublieLaFin", perdre=8), 16),
    (fausse("Geante", capacite=(0xffffffff, 512)), 7), (fausse("Vide", capacite=(0, 512)), 7),
    (fausse("Rognee", capacite=(1000, 512)), 8), (fausse("Secteurs", capacite=(200000, 0x80000200)), 6),
    (fausse("Avertie", sense_fixe=(6, 0x29, 0)), 14), (fausse("Defaut", sense_fixe=(3, 0x11, 0)), 14),
    (fausse("Lecteur", inquiry=5), 4), (Muette, 2),
)
COMPOSITES = (
    fausse("TroisVoies", interfaces=(faux_usb.interface(faux_usb.BOT, (*faux_usb.VOIES, (0x83, 2, 512, 0))),)),
    fausse("DeuxEntrees", interfaces=(faux_usb.interface(faux_usb.BOT, ((0x81, 2, 512, 0), (0x82, 2, 512, 0))),)),
    fausse("DeuxCles", interfaces=(faux_usb.interface(faux_usb.BOT, faux_usb.VOIES),
                                   faux_usb.interface(faux_usb.BOT, ((0x83, 2, 512, 0), (0x04, 2, 512, 0)), 1))),
    fausse("PaquetsNuls", interfaces=(faux_usb.interface(faux_usb.BOT, ((0x81, 2, 0, 0), (0x02, 2, 512, 0))),)),
    fausse("AutreProtocole", interfaces=(faux_usb.interface((8, 6, 0x51), faux_usb.VOIES),)),
)


def simuler(m, classe, id_):
    """Branche un appareil simulé portant l'image exacte de la clé de démarrage."""
    chemin = m.d / f"{id_}.sock"
    a = classe(chemin, m.avant)
    a.start()
    m.qmp("chardev-add", id=id_, backend={"type": "socket", "data": {"addr": {"type": "unix", "data": {"path": str(chemin)}}, "server": False}})
    m.brancher("usb-redir", id_ + "d", chardev=id_)
    return a


def retirer(m, id_):
    m.debrancher(id_ + "d")


def cantonner(a, n):
    zones = creer()[1][n - 1]
    for l in a.ecrits:
        if not any(o <= l * S < o + t for o, t in zones):
            raise Echec(f"{type(a).__name__} : secteur {l} écrit hors de l'emplacement")


def menteuses(part):
    def scenario(m):
        m.ouvrir()
        m.journal(1)
        m.avant = verifier(m.avant, (m.d / "cle.img").read_bytes(), (1,))
        # Témoin : la clé simulée, honnête, est bien acceptée.
        for k, (classe, motif) in enumerate(((faux_usb.Cle, 0), *FAUSSES[part::3])):
            id_ = f"f{k}"
            a = simuler(m, classe, id_)
            m.slot_cle()
            m.accorder()
            try:
                m.journal(2, 0) if motif == 0 else m.journal(motif=motif)
            except Echec as e:
                raise Echec(f"{classe.__name__} : {e}")
            cantonner(a, 2)
            # La table changée après coup se voit au dernier contrôle.
            if motif not in (0, 16) and classe is not Changeante and a.ecrits:
                raise Echec(f"{classe.__name__} : écriture après un mensonge")
            m.taper("a", "04")
            retirer(m, id_)
        m.comparer()
    scenario.__doc__ = f"Clés qui mentent, groupe {part + 1} : abandon au premier mensonge, clavier toujours servi."
    return scenario


m1_menteuses, m2_menteuses, m3_menteuses = (menteuses(i) for i in range(3))


def m4_composites(m):
    """Clés aux descripteurs incohérents ou qui sont deux choses à la fois : jamais proposées."""
    m.slot_cle()
    m.premier_clavier()
    m.ordre("r")
    for k, classe in enumerate(COMPOSITES):
        a = simuler(m, classe, f"f{k}")
        m.attendre(r"USB (refuse|echec) port=\d+")
        m.absent("support|arrivee", 0.5)
        retirer(m, f"f{k}")
        if a.lectures or a.ecrits:
            raise Echec("clé refusée mais lue")
    # Clé et clavier dans un même appareil : jugé comme un clavier, sans stockage.
    simuler(m, fausse("CleClavier", interfaces=(faux_usb.interface(faux_usb.BOT, faux_usb.VOIES), CLAVIER)), "k")
    m.attendre("USB clavier bloque")
    m.absent("support", 0.5)
    m.comparer()


def m5_lente(m):
    """Clé lente à dessein : le clavier reste servi, et l'accord finit par tomber."""
    m.ouvrir()
    m.journal(1)
    m.avant = verifier(m.avant, (m.d / "cle.img").read_bytes(), (1,))
    simuler(m, fausse("Lente", lenteur=0.5), "l")
    m.slot_cle()
    m.accorder()
    m.attendre("support ouvert")
    for _ in range(5):
        m.taper("a", "04")
    retirer(m, "l")
    m.attendre(r"message=JournalRefuse\(1\)")
    m.comparer()



def disque_uas(m, id_, port=None):
    """Boîtier UAS portant une copie de la clé."""
    f = m.d / f"{id_}.img"
    f.write_bytes(m.avant)
    m.qmp("blockdev-add", **{"driver": "raw", "node-name": id_, "file": {"driver": "file", "filename": str(f)}})
    m.brancher("usb-uas", id_ + "u", port)
    m.qmp("device_add", driver="scsi-hd", id=id_ + "h", bus=id_ + "u.0", drive=id_)
    m.qmp("qom-set", path=f"/machine/peripheral/{id_}u", property="attached", value=True)
    return f


def u1_uas(m):
    """Boîtier UAS, USB 3 avec flux : accord, dépôt, relecture, retrait en pleine écriture."""
    m.ouvrir()
    m.journal(1)
    m.avant = verifier(m.avant, (m.d / "cle.img").read_bytes(), (1,))
    f = disque_uas(m, "x")
    m.slot_cle()
    m.accorder()
    m.attendre("arrivee .*fonction=support-uas")
    m.journal(2)
    verifier(m.avant, f.read_bytes(), (2,))
    m.taper("a", "04")
    m.debrancher("xu")
    # Deux secondes par écriture : retiré pendant le dépôt.
    m.qmp("object-add", **{"qom-type": "throttle-group", "id": "lent", "limits": {"iops-write": 2}})
    f = m.d / "y.img"
    f.write_bytes(m.avant)
    m.qmp("blockdev-add", **{"driver": "throttle", "node-name": "y", "throttle-group": "lent",
                             "file": {"driver": "raw", "file": {"driver": "file", "filename": str(f)}}})
    m.brancher("usb-uas", "yu")
    m.qmp("device_add", driver="scsi-hd", id="yh", bus="yu.0", drive="y")
    m.qmp("qom-set", path="/machine/peripheral/yu", property="attached", value=True)
    m.accorder()
    m.attendre("support ouvert")
    while f.read_bytes() == m.avant:
        time.sleep(0.02)
    m.debrancher("yu")
    m.attendre(r"message=JournalRefuse\(1\)")
    verifier(m.avant, f.read_bytes(), (), 2)
    m.comparer()


class CleUas(faux_usb.Uas):
    pass


FAUSSES_UAS = ((CleUas, 0), (fausse("Etiquette", faux_usb.Uas, ment=(12, lambda b: b[:3] + bytes([b[3] ^ 0x40]) + b[4:])), 3),
               (fausse("Inconnu", faux_usb.Uas, ment=(5, lambda b: b"\x09" + b[1:])), 3),
               (fausse("Reponse", faux_usb.Uas, ment=(9, lambda b: bytes([4, 0, *b[2:4], 0, 0, 0, 2]))), 3),
               (fausse("Tronque", faux_usb.Uas, ment=(8, lambda b: b[:3])), 3),
               (fausse("SansEtat", faux_usb.Uas, ment=(20, lambda b: None)), 2),
               (fausse("CourteUas", faux_usb.Uas, donnees=lambda s, op, lba, b: b[:-256] if op == 0x28 else b), 3),
               (fausse("DebordeUas", faux_usb.Uas, donnees=lambda s, op, lba, b: faux_usb.BABBLE if op == 0x28 else b), 2))


def u2_uas_menteurs(m):
    """Boîtiers UAS en USB 2, seconde alternative choisie, puis réponses fausses."""
    m.ouvrir()
    m.journal(1)
    m.avant = verifier(m.avant, (m.d / "cle.img").read_bytes(), (1,))
    for k, (classe, motif) in enumerate(FAUSSES_UAS):
        a = simuler(m, classe, f"f{k}")
        m.slot_cle()
        m.accorder()
        m.attendre("arrivee .*fonction=support-uas")
        try:
            m.journal(2) if motif == 0 else m.journal(motif=motif)
        except Echec as e:
            raise Echec(f"{classe.__name__} : {e}")
        cantonner(a, 2)
        if motif and a.ecrits:
            raise Echec(f"{classe.__name__} : écriture après un mensonge")
        m.taper("a", "04")
        retirer(m, f"f{k}")
    m.comparer()


for _i, _f in enumerate((m1_menteuses, m2_menteuses, m3_menteuses), 1):
    _f.__name__ = f"m{_i}_menteuses"
SCENARIOS = {f.__name__.replace("_", "-"): f for f in (
    s1_depot, s2_refus, s3_sans_clavier, s4_autre_cle, s5_huit, s6_retraits, s7_protegee, s8_table, s9_verrou,
    s10_faux_accord, s11_pas_un_disque, s12_secteurs, s13_vraie_cle, h11_journal,
    m1_menteuses, m2_menteuses, m3_menteuses, m4_composites, m5_lente, u1_uas, u2_uas_menteurs)}


def dialoguer(m, nom):
    pilote.SCENARIOS = SCENARIOS
    return pilote.dialoguer(m, nom)


def main():
    pilote.SCENARIOS = SCENARIOS
    # Le moteur commun compare l'image entière ; ici, `comparer` l'a déjà fait.
    banc.empreinte, origine = (lambda p: None if Path(p).name == "cle.img" else origine(p)), banc.empreinte
    banc.main(__doc__, SCENARIOS, Machine, dialoguer, r"^(USB|GARDE|NovaOS|PROC)")


if __name__ == "__main__":
    main()
