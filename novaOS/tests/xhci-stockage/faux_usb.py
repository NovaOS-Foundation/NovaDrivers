# SPDX-License-Identifier: MIT
"""Appareil USB entièrement simulé, branché dans QEMU par `usb-redir`.

Seule partie du protocole usbredir utile ici : annonce de l'appareil, requêtes de
contrôle, transferts Bulk. L'appareil ment comme on le lui demande, ce que les
clés de QEMU ne savent pas faire. Aucun matériel ni pilote de la machine hôte.
"""
import socket
import struct
import threading
import time

HELLO, CONNECT, DISCONNECT, RESET, IFACES, EPS, SET_CONF, GET_CONF, CONF = range(9)
SET_ALT, GET_ALT, ALT = 9, 10, 11
CANCEL, CTRL, BULK = 21, 100, 101
OK, IOERROR, STALL, BABBLE = 0, 3, 4, 6
# Version de l'appareil, taille des paquets, numéros de 64 bits, longueurs de 32 bits.
CAPS = 1 << 1 | 1 << 4 | 1 << 5 | 1 << 6


def interface(classe, eps, numero=0):
    d = bytes([9, 4, numero, 0, len(eps), *classe, 0])
    return d + b"".join(struct.pack("<BBBBHB", 7, 5, a, t, m, i) for a, t, m, i in eps)


BOT = (8, 6, 0x50)
VOIES = ((0x81, 2, 512, 0), (0x02, 2, 512, 0))


class Appareil(threading.Thread):
    """`interfaces` : descripteurs bruts. `bulk_out(b)` et `bulk_in(n)` à définir."""
    interfaces = (interface(BOT, VOIES),)

    def __init__(self, chemin):
        super().__init__(daemon=True)
        self.ecoute = socket.socket(socket.AF_UNIX)
        self.ecoute.bind(str(chemin))
        self.ecoute.listen(1)
        self.attente = []  # lectures sans réponse : (id, adresse, longueur)
        self.parti = False
        self.verrou = threading.Lock()

    def config(self):
        d = b"".join(self.interfaces)
        return struct.pack("<BBHBBBBB", 9, 2, 9 + len(d), len(self.interfaces), 1, 0, 0x80, 50) + d

    def device(self):
        return struct.pack("<BBHBBBBHHHBBBB", 18, 1, 0x200, 0, 0, 0, 64, 0x1209, 0x0261, 0x100, 0, 0, 0, 1)

    def envoyer(self, type_, id_, corps):
        with self.verrou:
            try:
                self.s.sendall(struct.pack("<III" if type_ == HELLO else "<IIQ", type_, len(corps), id_) + corps)
            except OSError:
                self.parti = True

    def recevoir(self, n):
        b = b""
        while len(b) < n:
            x = self.s.recv(n - len(b))
            if not x:
                raise EOFError
            b += x
        return b

    def run(self):
        self.s, _ = self.ecoute.accept()
        self.envoyer(HELLO, 0, b"faux-usb".ljust(64, b"\0") + struct.pack("<I", CAPS))
        try:
            entete = struct.Struct("<III")  # celui de l'annonce ; les suivants sont plus longs
            while True:
                t, n, i = entete.unpack(self.recevoir(entete.size))
                entete = struct.Struct("<IIQ")
                self.traiter(t, i, self.recevoir(n))
        except (EOFError, OSError):
            self.parti = True

    def annoncer(self):
        liste, eps = [], {}
        for d in self.interfaces:
            o, courante = 0, None
            while o < len(d) and d[o]:
                if d[o + 1] == 4:
                    courante = d[o + 2]
                    liste.append((d[o + 2], d[o + 5], d[o + 6], d[o + 7]))
                elif d[o + 1] == 5:
                    a = d[o + 2]
                    eps[(a & 15) + (16 if a & 128 else 0)] = (d[o + 3] & 3, d[o + 6], courante, struct.unpack_from("<H", d, o + 4)[0])
                o += d[o]
        c = lambda k: bytes(x[k] for x in liste).ljust(32, b"\0")  # noqa: E731
        self.envoyer(IFACES, 0, struct.pack("<I", len(liste)) + c(0) + c(1) + c(2) + c(3))
        p = [eps.get(k, (0 if k in (0, 16) else 255, 0, 0, 64 if k in (0, 16) else 0)) for k in range(32)]
        self.envoyer(EPS, 0, bytes(x[0] for x in p) + bytes(x[1] for x in p) + bytes(x[2] for x in p) + struct.pack("<32H", *(x[3] for x in p)))

    def traiter(self, t, i, b):
        if t == HELLO:
            self.annoncer()
            self.envoyer(CONNECT, 0, struct.pack("<BBBBHHH", 2, 0, 0, 0, 0x1209, 0x0261, 0x100))
        elif t == SET_CONF:
            self.envoyer(CONF, i, bytes([OK, b[0]]))
        elif t == GET_CONF:
            self.envoyer(CONF, i, bytes([OK, 1]))
        elif t in (SET_ALT, GET_ALT):
            self.envoyer(ALT, i, bytes([OK, b[0], b[1] if t == SET_ALT else 0]))
        elif t == CANCEL:
            self.attente = [x for x in self.attente if x[0] != i]
        elif t == CTRL:
            ep, req, typ, _, val, idx, n = struct.unpack_from("<BBBBHHH", b)
            statut, d = self.controle(typ, req, val, idx, n)
            d = d[:n] if typ & 128 else b""
            self.envoyer(CTRL, i, struct.pack("<BBBBHHH", ep, req, typ, statut, val, idx, len(d) if typ & 128 else n) + d)
        elif t == BULK:
            ep, _, n, flux, haut = struct.unpack_from("<BBHIH", b)
            n |= haut << 16
            if ep & 128:
                r = self.bulk_in(n)
                statut, d = (OK, r) if isinstance(r, bytes) else (r, b"") if r is not None else (None, b"")
            else:
                statut, d = self.bulk_out(b[10:]), b""
            # Sans statut : l'appareil se tait, le transfert reste en vol.
            if statut is not None:
                self.envoyer(BULK, i, struct.pack("<BBHIH", ep, statut, (len(d) if ep & 128 else n) & 0xffff, flux, (len(d) if ep & 128 else n) >> 16) + d)

    def controle(self, typ, req, val, _idx, _n):
        if (typ, req) == (0x80, 6) and val >> 8 in (1, 2):
            return OK, self.device() if val >> 8 == 1 else self.config()
        if typ & 0x7f in (0, 1, 2) and req in (0, 1, 3, 9, 11):
            return OK, bytes(2)
        return STALL, b""

    def retirer(self):
        self.envoyer(DISCONNECT, 0, b"")

    def bulk_out(self, _b):
        return OK

    def bulk_in(self, _n):
        return None


class Cle(Appareil):
    """Clé BOT sur une image en mémoire. Les attributs sont autant de mensonges."""
    capacite = None      # (dernier secteur, taille)
    repli = None         # adresses repliées au-delà
    perdre = None        # écritures oubliées à partir de la n-ième
    inquiry = 0
    sense_fixe = None    # toute commande de lecture échoue ainsi
    lenteur = 0.0        # secondes avant chaque état

    def __init__(self, chemin, image):
        super().__init__(chemin)
        self.d = bytearray(image)
        self.ecrits = []
        self.lectures = {}
        self.sorties = []
        self.recoit = None
        self.sense = (0, 0, 0)
        self.etats = 0

    # À redéfinir : `csw(b)` et `donnees(op, lba, b)` rendent ce qui part, un
    # statut d'erreur, ou None pour se taire.
    def csw(self, b):
        return b

    def donnees(self, _op, _lba, b):
        return b

    def finir(self, tag, reste=0, etat=0):
        self.etats += 1
        self.sorties.append(lambda: self.csw(b"USBS" + tag + struct.pack("<IB", reste, etat)))

    def echouer(self, tag, n, entree, sense):
        self.sense = sense
        if n and entree:
            self.sorties.append(lambda: STALL)
        self.finir(tag, n, 1)

    def place(self, lba):
        return (lba % self.repli if self.repli else lba) * 512

    def bulk_in(self, _n):
        if not self.sorties:
            return None
        if self.lenteur:
            time.sleep(self.lenteur)
        r = self.sorties.pop(0)()
        return r

    def bulk_out(self, b):
        if self.recoit:
            tag, lba = self.recoit
            self.recoit = None
            for k in range(0, len(b), 512):
                self.ecrits.append(lba + k // 512)
                if self.perdre is None or len(self.ecrits) < self.perdre:
                    p = self.place(lba + k // 512)
                    self.d[p:p + 512] = b[k:k + 512]
            self.finir(tag)
            return OK
        assert len(b) == 31 and b[:4] == b"USBC"
        tag, n, entree = b[4:8], struct.unpack_from("<I", b, 8)[0], b[12] == 0x80
        cdb = b[15:15 + b[14]]
        op, lba = cdb[0], struct.unpack_from(">I", cdb, 2)[0] if len(cdb) == 10 else 0
        if op == 0x2a:
            self.recoit = tag, lba
            return OK
        if op == 0x28:
            if self.sense_fixe:
                self.echouer(tag, n, entree, self.sense_fixe)
                return OK
            d = b"".join(bytes(self.d[self.place(lba + k):self.place(lba + k) + 512]).ljust(512, b"\0") for k in range(n // 512))
            self.lectures[lba] = self.lectures.get(lba, 0) + 1
        elif op == 0x12:
            d = bytes([self.inquiry, 0x80, 4, 2, 31]) + bytes(31)
        elif op == 0x25:
            d = struct.pack(">II", *(self.capacite or (len(self.d) // 512 - 1, 512)))
        elif op == 3:
            d = bytes([0x70, 0, self.sense[0], 0, 0, 0, 0, 10, 0, 0, 0, 0, self.sense[1], self.sense[2], 0, 0, 0, 0])
        elif op in (0, 0x35):
            self.finir(tag)
            return OK
        else:
            self.echouer(tag, n, entree, (5, 0x20, 0))
            return OK
        self.sorties.append(lambda: self.donnees(op, lba, d))
        self.finir(tag)
        return OK


def role(n):
    return bytes([4, 0x24, n, 0])


def voies_uas():
    """BOT en alternative 0, UAS en alternative 1, comme les boîtiers du commerce."""
    d = bytearray(interface((8, 6, 0x62), ()))
    d[3], d[4] = 1, 4
    for a, n in ((0x04, 1), (0x83, 2), (0x81, 3), (0x02, 4)):
        d += struct.pack("<BBBBHB", 7, 5, a, 2, 512, 0) + role(n)
    return interface(BOT, VOIES) + bytes(d)


class Uas(Cle):
    """Même clé derrière UAS sans flux (USB 2). `ment` modifie le n-ième état."""
    interfaces = (voies_uas(),)
    ment = None

    def __init__(self, chemin, image):
        super().__init__(chemin, image)
        self.messages = 0
        self.etats_uas = []
        self.file = []
        self.alt = 0

    def traiter(self, t, i, b):
        if t == SET_ALT:
            self.alt = b[1]
        if t != BULK:
            return super().traiter(t, i, b)
        assert self.alt == 1, "transfert UAS sans choisir l'alternative"
        ep, _, n, flux, haut = struct.unpack_from("<BBHIH", b)
        n |= haut << 16
        # Une lecture sans réponse prête reste en attente.
        if ep & 128:
            self.file.append((ep, i, n, flux))
        else:
            self.repondre(i, ep, OK, b"", n, flux)
            self.recevoir_iu(b[10:]) if ep == 4 else self.recevoir_donnees(b[10:])
        self.servir()

    def repondre(self, i, ep, statut, d, n, flux):
        self.envoyer(BULK, i, struct.pack("<BBHIH", ep, statut, n & 0xffff, flux, n >> 16) + d)

    def dire(self, b):
        self.messages += 1
        if self.ment and self.messages == self.ment[0]:
            b = self.ment[1](b)
        if b is not None:
            self.etats_uas.append(b)

    def recevoir_iu(self, b):
        assert len(b) == 32 and b[0] == 1
        cdb = b[16:26]
        n = {0x12: 36, 0x25: 8, 0x28: cdb[8] * 512, 0x2a: cdb[8] * 512}.get(cdb[0], 0)
        self.tag = b[2:4]
        self.bulk_out(b"USBC" + b[2:4] + bytes(2) + struct.pack("<IBBB", n, 0, 0, 10) + cdb + bytes(6))
        if self.recoit:
            self.dire(bytes([7, 0]) + self.tag)
        elif n and len(self.sorties) == 2:
            self.dire(bytes([6, 0]) + self.tag)
        else:
            self.conclure()

    def recevoir_donnees(self, b):
        self.bulk_out(b)
        self.conclure()

    def conclure(self):
        csw = self.sorties.pop()()
        del self.sorties[:]
        s = bytes([0x70, 0, self.sense[0], 0, 0, 0, 0, 10, 0, 0, 0, 0, *self.sense[1:], 0, 0, 0, 0]) if csw[12] else b""
        self.dire(bytes([3, 0]) + self.tag + bytes([0, 0, 2 if csw[12] else 0]) + bytes(7) + struct.pack(">H", len(s)) + s)

    def servir(self):
        for x in list(self.file):
            ep, i, n, flux = x
            if ep == 0x83 and self.etats_uas:
                d = self.etats_uas.pop(0)
            elif ep == 0x81 and len(self.sorties) == 2:
                d = self.sorties.pop(0)()
                self.conclure()
            else:
                continue
            self.file.remove(x)
            statut, d = (OK, d) if isinstance(d, bytes) else (d, b"")
            self.repondre(i, ep, statut, d, len(d), flux)
            return self.servir()
