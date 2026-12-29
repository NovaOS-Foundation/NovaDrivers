// SPDX-License-Identifier: MIT
//! Automates du contrôleur : initialisation (§4.2), commandes (§4.6),
//! préparation de port (§4.3.1), adressage et transferts de contrôle
//! (§4.3.2 à §4.3.5, §4.11.2.2), endpoints Bulk et Interrupt, annulation et
//! retrait d'un slot. Fonctionnement par scrutation, sans interruption.
//!
//! Ce module désigne les appareils par leur slot, que le contrôleur
//! réattribue. Seule [`crate::Pile`], qui date chaque appareil, est destinée
//! aux pilotes de classe.
use crate::anneau::{Evenements, Producteur, TRB_PAR_SEGMENT};
use crate::contexte::{self, Geometrie};
use crate::memoire::{Dma, Materiel};
use crate::registres::*;
use crate::trb::{self, Trb};
use crate::usb;
use crate::Erreur;

/// Slots gérés par cette incarnation (CONFIG.MaxSlotsEn plafonné).
pub const MAX_SLOTS: usize = 32;
/// Plages Supported Protocol retenues.
pub const MAX_PROTOCOLES: usize = 4;
/// Pages scratchpad acceptées.
pub const MAX_SCRATCHPAD: usize = 256;
/// Tampon de transfert de contrôle par slot.
pub const TAMPON_CONTROLE: usize = 1024;
/// Endpoints ouverts par slot, hors EP0.
pub const MAX_EP: usize = 4;
/// Tampon d'un endpoint : longueur maximale d'un transfert.
pub const TAMPON_EP: usize = 4096;
/// Ports racine suivis : un bit par port.
const MAX_PORTS: u8 = 63;

// Délais (µs).
const D_ARRET: u32 = 100_000;
const D_RESET: u32 = 1_000_000;
const D_LEGACY: u32 = 1_000_000;
const D_DEMARRAGE: u32 = 100_000;
const D_COMMANDE: u32 = 1_000_000;
const D_PORT: u32 = 500_000;
const D_CONTROLE: u32 = 5_000_000;
/// Derrière un port racine où un appareil s'est tu une fois : le délai de l'USB 2.0 (§9.2.6.4)
/// et rien de plus. Un hub plein d'appareils muets figerait sinon tout l'USB plus d'une minute.
const D_CONTROLE_COURT: u32 = 500_000;
const PAS: u32 = 10;
/// Tableau primaire de quatre flux de seize octets.
const FLUX_OCTETS: usize = 64;

#[derive(Clone, Copy, Debug, Default)]
pub struct Protocole {
    /// Révision majeure (2 ou 3).
    pub majeure: u8,
    pub mineure: u8,
    pub premier_port: u8,
    pub nb_ports: u8,
}

/// Capacités lues à l'initialisation.
#[derive(Clone, Copy, Debug, Default)]
pub struct Capacites {
    pub caplength: u8,
    pub version: u16,
    pub max_slots: u8,
    pub max_intrs: u16,
    pub max_ports: u8,
    pub scratchpad: u16,
    pub erst_max: u8,
    pub ac64: bool,
    pub csz64: bool,
    /// Tableaux de quatre flux au moins (MaxPSASize, §5.3.6).
    pub flux: bool,
    pub pagesize: u32,
    pub dboff: u32,
    pub rtsoff: u32,
    pub legacy: Option<u32>,
    pub protocoles: [Protocole; MAX_PROTOCOLES],
    pub nb_protocoles: usize,
}

/// Bilan d'initialisation, pour le rapport.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bilan {
    /// Le BIOS détenait le contrôleur (Legacy Support) avant la reprise.
    pub bios_detenteur: bool,
    /// Le contrôleur tournait à la reprise.
    pub trouve_en_marche: bool,
    pub us_arret: u32,
    pub us_reset: u32,
    pub slots_actives: u8,
    pub usbsts: u32,
}

/// Anomalies relevées : événements refusés ou sans destinataire.
#[derive(Clone, Copy, Debug, Default)]
pub struct Anomalies {
    /// Événement désignant une adresse hors des anneaux de l'incarnation.
    pub hors_anneau: u32,
    /// Événement valide mais sans attente correspondante.
    pub orphelins: u32,
    /// Événement de type inconnu ou d'erreur du contrôleur.
    pub inconnus: u32,
    pub dernier: Trb,
}

/// Position d'un appareil sur le bus (§8.9 USB 3.2 pour la route).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Place {
    /// Port racine.
    pub port: u8,
    pub vitesse: u8,
    /// Route String : un port de hub par quartet.
    pub route: u32,
    /// Nombre de hubs traversés.
    pub profondeur: u8,
    /// Slot du hub parent et port sur ce hub, ou zéros pour un port racine.
    pub parent: u8,
    pub port_parent: u8,
    /// Slot et port du hub High Speed qui traduit, ou zéros.
    pub tt: (u8, u8),
}

/// Mémoire d'un slot. Elle ne change de main qu'après Disable Slot.
#[derive(Clone, Copy)]
struct Cadres {
    sortie: Dma,
    entree: Dma,
    tampon: Dma,
    ep0: Dma,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EtatEp {
    Libre,
    /// IOVA du TRB publié et longueur demandée.
    EnVol(u64, u32),
    /// Code de complétion et octets transférés.
    Fini(u8, u32),
}

struct Ep {
    desc: usb::Endpoint,
    anneau: Producteur,
    tampon: Dma,
    etat: EtatEp,
    /// Un seul flux, le premier : une commande à la fois.
    a_flux: bool,
}

struct Slot {
    place: Place,
    sortie: Dma,
    entree: Dma,
    tampon: Dma,
    ep0: Producteur,
    eps: [Option<Ep>; MAX_EP],
}
impl Slot {
    fn ep(&mut self, dci: u8) -> Option<&mut Ep> {
        self.eps.iter_mut().flatten().find(|e| e.desc.dci() == dci)
    }
}

/// Réserve bornée de tampons rendus par le contrôleur.
struct Reserve<T: Copy, const N: usize> {
    v: [Option<T>; N],
    n: usize,
}
impl<T: Copy, const N: usize> Reserve<T, N> {
    const fn neuve() -> Self {
        Self { v: [None; N], n: 0 }
    }
    fn rendre(&mut self, t: T) {
        self.v[self.n] = Some(t);
        self.n += 1;
    }
    fn prendre(&mut self) -> Option<T> {
        self.n = self.n.checked_sub(1)?;
        self.v[self.n].take()
    }
}

/// Périphérique énuméré.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Peripherique {
    pub port: u8,
    pub vitesse: u8,
    pub slot: u8,
    pub adresse: u8,
    pub etat_slot: u8,
    pub mps0: u16,
    pub device: usb::Device,
    pub config: usb::Configuration,
    pub interfaces: usb::Interfaces,
    /// Alternative UAS utilisable sur ce contrôleur.
    pub uas: Option<usb::Support>,
    /// Octets de configuration effectivement lus.
    pub lus_config: u16,
}

pub struct Controleur<H: Materiel> {
    pub hw: H,
    pub cap: Capacites,
    pub bilan: Bilan,
    pub anomalies: Anomalies,
    g: Geometrie,
    op: u32,
    rt: u32,
    db: u32,
    dcbaa: Dma,
    cmd: Producteur,
    ev: Evenements,
    slots: [Option<Slot>; MAX_SLOTS + 1],
    cadres: Reserve<Cadres, MAX_SLOTS>,
    cadres_ep: Reserve<(Dma, Dma), { MAX_SLOTS * MAX_EP }>,
    /// Slots dont Disable Slot n'a pas été confirmé : leur mémoire n'est
    /// jamais réutilisée.
    pub slots_perdus: u32,
    /// Ports signalés par un Port Status Change Event (bit n = port n).
    pub changements: u64,
    /// Ports racine derrière lesquels un appareil s'est tu, jusqu'au redémarrage du pilote.
    muets: u64,
}

fn attendre<H: Materiel>(hw: &mut H, delai: u32, mut ok: impl FnMut(&mut H) -> bool) -> Option<u32> {
    let mut t = 0;
    loop {
        if ok(hw) {
            return Some(t);
        }
        if t >= delai {
            return None;
        }
        hw.attendre_us(PAS);
        t += PAS;
    }
}

fn lire_capacites<H: Materiel>(hw: &mut H) -> Result<Capacites, Erreur> {
    let v0 = hw.lire32(CAPLENGTH);
    if v0 == 0xffff_ffff {
        return Err(Erreur::Refus("BAR0 muet"));
    }
    let hcs1 = hw.lire32(HCSPARAMS1);
    let hcs2 = hw.lire32(HCSPARAMS2);
    let hcc1 = hw.lire32(HCCPARAMS1);
    let mut c = Capacites {
        caplength: v0 as u8,
        version: (v0 >> 16) as u16,
        max_slots: hcs1 as u8,
        max_intrs: ((hcs1 >> 8) & 0x7ff) as u16,
        max_ports: (hcs1 >> 24) as u8,
        scratchpad: ((((hcs2 >> 21) & 0x1f) << 5) | ((hcs2 >> 27) & 0x1f)) as u16,
        erst_max: ((hcs2 >> 4) & 0xf) as u8,
        ac64: hcc1 & 1 != 0,
        csz64: hcc1 & (1 << 2) != 0,
        flux: hcc1 >> 12 & 0xf != 0,
        dboff: hw.lire32(DBOFF) & !3,
        rtsoff: hw.lire32(RTSOFF) & !0x1f,
        ..Default::default()
    };
    if c.caplength < 0x20 || c.version < 0x0090 || c.max_slots == 0 || c.max_ports == 0 || c.max_intrs == 0 {
        return Err(Erreur::Refus("capacités incohérentes"));
    }
    if c.dboff < 0x20 || c.rtsoff < 0x20 {
        return Err(Erreur::Refus("DBOFF/RTSOFF"));
    }
    if c.max_ports > MAX_PORTS {
        return Err(Erreur::Refus("trop de ports racine"));
    }
    // Capacités étendues : liste chaînée en mots de 32 bits.
    let mut off = ((hcc1 >> 16) & 0xffff) * 4;
    let mut garde = 0;
    while off != 0 && off < 0x1_0000 && garde < 64 {
        let v = hw.lire32(off);
        match v as u8 {
            XCAP_LEGACY if c.legacy.is_none() => c.legacy = Some(off),
            XCAP_PROTOCOLE if c.nb_protocoles < MAX_PROTOCOLES => {
                let d2 = hw.lire32(off + 8);
                c.protocoles[c.nb_protocoles] = Protocole {
                    majeure: (v >> 24) as u8,
                    mineure: (v >> 16) as u8,
                    premier_port: d2 as u8,
                    nb_ports: (d2 >> 8) as u8,
                };
                c.nb_protocoles += 1;
            }
            _ => {}
        }
        let suivant = (v >> 8) & 0xff;
        if suivant == 0 {
            break;
        }
        off += suivant * 4;
        garde += 1;
    }
    Ok(c)
}

impl<H: Materiel> Controleur<H> {
    /// Prise de possession, arrêt, reset et mise en route (§4.2).
    pub fn initialiser(mut hw: H) -> Result<Self, Erreur> {
        let cap = lire_capacites(&mut hw)?;
        let op = cap.caplength as u32;
        let mut bilan = Bilan::default();

        // 1. Legacy Support : demande OS, attente de la libération BIOS, SMI coupées.
        if let Some(l) = cap.legacy {
            let v = hw.lire32(l);
            if v & LEGACY_BIOS != 0 {
                bilan.bios_detenteur = true;
                hw.ecrire32(l, v | LEGACY_OS);
                attendre(&mut hw, D_LEGACY, |h| h.lire32(l) & LEGACY_BIOS == 0)
                    .ok_or(Erreur::Delai("libération BIOS (Legacy Support)"))?;
            } else if v & LEGACY_OS == 0 {
                hw.ecrire32(l, v | LEGACY_OS);
            }
            let ctl = hw.lire32(l + 4);
            hw.ecrire32(l + 4, (ctl & !0x0000_e011) | 0xe000_0000);
        }

        // 2. Arrêt.
        if hw.lire32(op + USBSTS) & STS_HCH == 0 {
            bilan.trouve_en_marche = true;
            let c = hw.lire32(op + USBCMD);
            hw.ecrire32(op + USBCMD, c & !(CMD_RS | CMD_INTE));
            bilan.us_arret = attendre(&mut hw, D_ARRET, |h| h.lire32(op + USBSTS) & STS_HCH != 0)
                .ok_or(Erreur::Delai("arrêt (USBSTS.HCH)"))?;
        }

        // 3. Reset, puis Controller Not Ready.
        hw.ecrire32(op + USBCMD, CMD_HCRST);
        hw.attendre_us(1000);
        bilan.us_reset = attendre(&mut hw, D_RESET, |h| {
            h.lire32(op + USBCMD) & CMD_HCRST == 0 && h.lire32(op + USBSTS) & STS_CNR == 0
        })
        .ok_or(Erreur::Delai("reset (HCRST/CNR)"))?
            + 1000;

        let mut cap = cap;
        cap.pagesize = hw.lire32(op + PAGESIZE);
        if cap.pagesize & 1 == 0 {
            return Err(Erreur::Refus("pages de 4 Kio non prises en charge"));
        }

        // 4. Structures.
        let slots = cap.max_slots.min(MAX_SLOTS as u8);
        let g = Geometrie { t: if cap.csz64 { 64 } else { 32 } };
        let dcbaa = Self::dma_verifie(&mut hw, cap.ac64, (slots as usize + 1) * 8, 64)?;
        if cap.scratchpad as usize > MAX_SCRATCHPAD {
            return Err(Erreur::Refus("trop de pages scratchpad"));
        }
        if cap.scratchpad > 0 {
            let tab = Self::dma_verifie(&mut hw, cap.ac64, cap.scratchpad as usize * 8, 64)?;
            for i in 0..cap.scratchpad as usize {
                let p = Self::dma_verifie(&mut hw, cap.ac64, 4096, 4096)?;
                tab.ecrire64(i * 8, p.iova);
            }
            dcbaa.ecrire64(0, tab.iova);
        }
        let cmd = Producteur::neuf(&mut hw, TRB_PAR_SEGMENT)?;
        let ev = Evenements::neuf(&mut hw, TRB_PAR_SEGMENT)?;
        for d in [dcbaa, cmd.mem, ev.mem, ev.erst] {
            if !cap.ac64 && d.iova + d.octets as u64 > 1 << 32 {
                return Err(Erreur::Refus("IOVA au-delà de 4 Gio sans AC64"));
            }
        }

        // 5. Programmation (§4.2 étapes 2 à 8).
        let c = hw.lire32(op + CONFIG);
        hw.ecrire32(op + CONFIG, (c & !0xff) | slots as u32);
        hw.ecrire64(op + DCBAAP, dcbaa.iova);
        let (base, rcs) = cmd.reprise();
        hw.ecrire64(op + CRCR, base | rcs as u64);
        let ir = cap.rtsoff + IR0;
        hw.ecrire32(ir + ERSTSZ, 1);
        hw.ecrire64(ir + ERDP, ev.defile());
        hw.ecrire64(ir + ERSTBA, ev.erst.iova);
        // IMOD garde la valeur du reset (1 ms) : la liaison en est maîtresse.
        hw.ecrire32(ir + IMAN, 1); // IP acquitté, IE à 0 : scrutation
        hw.barriere();

        // 6. Démarrage.
        hw.ecrire32(op + USBCMD, CMD_RS);
        attendre(&mut hw, D_DEMARRAGE, |h| h.lire32(op + USBSTS) & STS_HCH == 0)
            .ok_or(Erreur::Delai("démarrage (USBSTS.HCH)"))?;
        let sts = hw.lire32(op + USBSTS);
        bilan.usbsts = sts;
        bilan.slots_actives = slots;
        if sts & (STS_HSE | STS_HCE) != 0 {
            return Err(Erreur::Controleur(sts));
        }
        Ok(Self {
            hw,
            cap,
            bilan,
            anomalies: Anomalies::default(),
            g,
            op,
            rt: cap.rtsoff,
            db: cap.dboff,
            dcbaa,
            cmd,
            ev,
            slots: core::array::from_fn(|_| None),
            cadres: Reserve::neuve(),
            cadres_ep: Reserve::neuve(),
            slots_perdus: 0,
            muets: 0,
            changements: 0,
        })
    }

    fn dma_verifie(hw: &mut H, ac64: bool, octets: usize, align: usize) -> Result<Dma, Erreur> {
        let d = hw.dma(octets, align)?;
        if d.octets < octets
            || d.iova % align as u64 != 0
            || (d.iova >> 16) != ((d.iova + octets as u64 - 1) >> 16)
            || (!ac64 && d.iova + octets as u64 > 1 << 32)
        {
            return Err(Erreur::Refus("tampon DMA non conforme"));
        }
        d.effacer();
        Ok(d)
    }

    fn dma(&mut self, octets: usize, align: usize) -> Result<Dma, Erreur> {
        Self::dma_verifie(&mut self.hw, self.cap.ac64, octets, align)
    }

    pub fn usbsts(&mut self) -> u32 {
        self.hw.lire32(self.op + USBSTS)
    }

    pub fn portsc(&mut self, port: u8) -> u32 {
        self.hw.lire32(self.op + portsc(port))
    }

    /// Révision majeure du protocole d'un port (2, 3) ou 0 si inconnue.
    pub fn protocole(&self, port: u8) -> u8 {
        self.cap.protocoles[..self.cap.nb_protocoles]
            .iter()
            .find(|p| port >= p.premier_port && (port as u16) < p.premier_port as u16 + p.nb_ports as u16)
            .map_or(0, |p| p.majeure)
    }

    /// Vérifie qu'un événement désigne une adresse publiée par cette
    /// incarnation. Les autres sont comptés et ignorés, jamais déréférencés.
    fn valide(&mut self, t: &Trb) -> bool {
        let ok = match t.type_() {
            trb::EV_COMMANDE => self.cmd.contient(t.ptr()),
            trb::EV_TRANSFERT => {
                let Some(sl) = self.slots.get_mut(t.slot() as usize).and_then(|x| x.as_mut()) else {
                    self.anomalies.hors_anneau += 1;
                    self.anomalies.dernier = *t;
                    return false;
                };
                if t.endpoint() == 1 {
                    sl.ep0.contient(t.ptr())
                } else {
                    let Some(ep) = sl.ep(t.endpoint()).filter(|e| e.anneau.contient(t.ptr())) else {
                        self.anomalies.hors_anneau += 1;
                        self.anomalies.dernier = *t;
                        return false;
                    };
                    match ep.etat {
                        EtatEp::EnVol(trb, l) if trb == t.ptr() => {
                            // Le résidu vient du matériel : plus long que la
                            // demande, il invalide le transfert.
                            let (cc, n) = match l.checked_sub(t.residu()) {
                                Some(n) => (t.cc(), n),
                                None => (trb::CC_TRB, 0),
                            };
                            // Arrêt sans longueur : aucun octet n'est cru.
                            ep.etat = EtatEp::Fini(cc, if cc == trb::CC_ARRETE_LONGUEUR { 0 } else { n });
                        }
                        // Stop Endpoint sur un anneau au repos (§4.6.9).
                        _ if (trb::CC_ARRETE..=trb::CC_ARRETE_COURT).contains(&t.cc()) => {}
                        _ => {
                            self.anomalies.orphelins += 1;
                            self.anomalies.dernier = *t;
                        }
                    }
                    return false;
                }
            }
            trb::EV_PORT => {
                let p = t.port();
                if p >= 1 && p <= self.cap.max_ports {
                    self.changements |= 1 << p;
                }
                return false;
            }
            _ => {
                self.anomalies.inconnus += 1;
                self.anomalies.dernier = *t;
                return false;
            }
        };
        if !ok {
            self.anomalies.hors_anneau += 1;
            self.anomalies.dernier = *t;
        }
        ok
    }

    /// Consomme les événements jusqu'à celui que `voulu` reconnaît.
    fn attendre_evenement(&mut self, delai: u32, nom: &'static str, mut voulu: impl FnMut(&Trb) -> bool) -> Result<Trb, Erreur> {
        let ir = self.rt + IR0;
        let mut t = 0u32;
        loop {
            while let Some(e) = self.ev.suivant(&mut self.hw) {
                let d = self.ev.defile();
                self.hw.ecrire64(ir + ERDP, d | ERDP_EHB);
                if !self.valide(&e) {
                    continue;
                }
                if voulu(&e) {
                    return Ok(e);
                }
                self.anomalies.orphelins += 1;
                self.anomalies.dernier = e;
            }
            let sts = self.hw.lire32(self.op + USBSTS);
            if sts & (STS_HSE | STS_HCE) != 0 {
                return Err(Erreur::Controleur(sts));
            }
            if t >= delai {
                return Err(Erreur::Delai(nom));
            }
            self.hw.attendre_us(PAS);
            t += PAS;
        }
    }

    /// Annonce les événements par interruption. La scrutation reste possible :
    /// une interruption perdue ne coûte qu'un délai.
    pub fn interruptions(&mut self) -> Result<(), Erreur> {
        self.hw.ecrire32(self.rt + IR0 + IMAN, 3);
        let c = self.hw.lire32(self.op + USBCMD);
        if c & CMD_RS == 0 {
            return Err(Erreur::Refus("contrôleur arrêté"));
        }
        self.hw.ecrire32(self.op + USBCMD, CMD_RS | CMD_INTE);
        Ok(())
    }

    /// Permet l'interruption suivante (§4.17.5). À appeler avant de consommer
    /// les événements : ceux qui suivent en lèveront une autre.
    pub fn acquitter_interruption(&mut self) {
        self.hw.ecrire32(self.op + USBSTS, STS_EINT);
        self.hw.ecrire32(self.rt + IR0 + IMAN, 3);
    }

    /// Ports racine signalés depuis le dernier appel.
    pub fn prendre_changements(&mut self) -> u64 {
        core::mem::take(&mut self.changements)
    }

    /// Consomme les événements en attente (ports et transferts), puis vérifie
    /// que le contrôleur fonctionne encore.
    pub fn pomper(&mut self) -> Result<(), Erreur> {
        self.drainer();
        let sts = self.usbsts();
        // Un contrôleur disparu répond tout à un : HSE et HCE sont alors levés.
        if sts & (STS_HSE | STS_HCE | STS_HCH) != 0 { Err(Erreur::Controleur(sts)) } else { Ok(()) }
    }

    /// Consomme les événements en attente (changements de port).
    pub fn drainer(&mut self) {
        let ir = self.rt + IR0;
        while let Some(e) = self.ev.suivant(&mut self.hw) {
            let d = self.ev.defile();
            self.hw.ecrire64(ir + ERDP, d | ERDP_EHB);
            if self.valide(&e) {
                self.anomalies.orphelins += 1;
                self.anomalies.dernier = e;
            }
        }
    }

    /// Publie une commande et attend sa complétion ; retourne l'événement.
    pub fn commande(&mut self, c: Trb) -> Result<Trb, Erreur> {
        let iova = self.cmd.pousser(&mut self.hw, c);
        self.hw.ecrire32(self.db, 0);
        let e = self.attendre_evenement(D_COMMANDE, crate::DELAI_COMMANDE, |e| {
            e.type_() == trb::EV_COMMANDE && e.ptr() == iova
        })?;
        Ok(e)
    }

    fn commande_ok(&mut self, c: Trb) -> Result<Trb, Erreur> {
        let e = self.commande(c)?;
        if e.cc() != trb::CC_SUCCES {
            return Err(Erreur::Completion(e.cc()));
        }
        Ok(e)
    }

    /// No Op Command : premier signe de vie de l'anneau de commandes.
    pub fn no_op(&mut self) -> Result<(), Erreur> {
        self.commande_ok(Trb::no_op()).map(|_| ())
    }

    /// Ports dont CCS est levé.
    pub fn ports_connectes(&mut self) -> u64 {
        let mut m = 0u64;
        for p in 1..=self.cap.max_ports {
            if self.portsc(p) & PS_CCS != 0 {
                m |= 1 << p;
            }
        }
        m
    }

    pub fn acquitter_port(&mut self, port: u8) {
        let a = self.op + portsc(port);
        let v = self.hw.lire32(a);
        self.hw.ecrire32(a, (v & PS_NEUTRE) | (v & PS_CHANGEMENTS));
    }

    /// Met le port en état activé et retourne sa vitesse (§4.3.1). USB2 :
    /// reset de port. USB3 : la liaison s'établit seule jusqu'à U0.
    pub fn preparer_port(&mut self, port: u8) -> Result<u8, Erreur> {
        if port == 0 || port > self.cap.max_ports {
            return Err(Erreur::Refus("numéro de port"));
        }
        let a = self.op + portsc(port);
        let mut v = self.hw.lire32(a);
        if v & PS_PP == 0 {
            self.hw.ecrire32(a, (v & PS_NEUTRE) | PS_PP);
            self.hw.attendre_us(20_000);
            v = self.hw.lire32(a);
        }
        if v & PS_CCS == 0 {
            return Err(Erreur::Refus("port sans périphérique"));
        }
        let usb3 = self.protocole(port) == 3 || (self.protocole(port) == 0 && vitesse(v) >= SUPER);
        if !usb3 && v & PS_PED == 0 {
            self.hw.ecrire32(a, (v & PS_NEUTRE) | PS_PR);
            attendre(&mut self.hw, D_PORT, |h| {
                let x = h.lire32(a);
                x & PS_PR == 0 && x & PS_PRC != 0
            })
            .ok_or(Erreur::Delai("reset de port (PRC)"))?;
            self.hw.attendre_us(10_000); // TRSTRCY
        } else if usb3 {
            attendre(&mut self.hw, D_PORT, |h| h.lire32(a) & PS_PED != 0)
                .ok_or(Erreur::Delai("liaison USB3 (PED)"))?;
        }
        self.acquitter_port(port);
        let v = self.hw.lire32(a);
        if v & PS_PED == 0 {
            return Err(Erreur::Refus("port non activé après reset"));
        }
        match vitesse(v) {
            FULL | LOW | HIGH | SUPER => Ok(vitesse(v)),
            _ => Err(Erreur::Refus("vitesse de port non prise en charge")),
        }
    }

    /// Transfert de contrôle sur l'EP0 d'un slot (§4.11.2.2). Données IN :
    /// copiées dans `lecture`. Retourne la longueur transférée.
    pub fn controle(&mut self, slot: u8, paquet: [u8; 8], lecture: &mut [u8]) -> Result<usize, Erreur> {
        let entrant = paquet[0] & 0x80 != 0;
        let longueur = u16::from_le_bytes([paquet[6], paquet[7]]) as usize;
        if !entrant && longueur != 0 {
            return Err(Erreur::Refus("contrôle OUT avec données"));
        }
        if longueur > TAMPON_CONTROLE || longueur > lecture.len() {
            return Err(Erreur::Refus("longueur de contrôle"));
        }
        let s = slot as usize;
        let Some(sl) = self.slots.get_mut(s).and_then(|x| x.as_mut()) else {
            return Err(Erreur::Refus("slot inconnu"));
        };
        let tampon = sl.tampon;
        let racine = 1u64 << sl.place.port;
        let delai = if self.muets & racine != 0 { D_CONTROLE_COURT } else { D_CONTROLE };
        // Rien d'un transfert précédent ne doit passer pour une réponse.
        tampon.effacer();
        let trt = if longueur == 0 { 0 } else { 3 };
        let demande = sl.ep0.pousser(&mut self.hw, Trb::setup(paquet, trt));
        let donnees = if longueur > 0 {
            Some(sl.ep0.pousser(&mut self.hw, Trb::data(tampon.iova, longueur as u32, true)))
        } else {
            None
        };
        let statut = sl.ep0.pousser(&mut self.hw, Trb::status(longueur == 0));
        self.hw.ecrire32(self.db + 4 * slot as u32, 1);

        let mut residu = 0u32;
        loop {
            let r = self.attendre_evenement(delai, "transfert de contrôle", |e| {
                // Une erreur peut désigner la première étape : l'ignorer ferait attendre tout le délai.
                e.type_() == trb::EV_TRANSFERT && e.slot() == slot && (e.ptr() == statut || Some(e.ptr()) == donnees || e.ptr() == demande)
            });
            let e = match r {
                Ok(e) => e,
                Err(Erreur::Delai(n)) => {
                    self.muets |= racine;
                    let _ = self.commande(Trb::stop_endpoint(slot, 1));
                    self.reprendre_ep0(slot)?;
                    return Err(Erreur::Delai(n));
                }
                Err(x) => return Err(x),
            };
            match e.cc() {
                trb::CC_SUCCES if e.ptr() == statut => break,
                trb::CC_SUCCES => continue,
                trb::CC_PAQUET_COURT if Some(e.ptr()) == donnees => {
                    residu = e.residu();
                    continue;
                }
                trb::CC_STALL => {
                    self.commande_ok(Trb::reset_endpoint(slot, 1))?;
                    self.reprendre_ep0(slot)?;
                    return Err(Erreur::Stall);
                }
                cc => {
                    if contexte::etat_ep(self.g, &self.slots[s].as_ref().ok_or(Erreur::Refus("slot"))?.sortie, 1) == 2 {
                        self.commande_ok(Trb::reset_endpoint(slot, 1))?;
                    }
                    self.reprendre_ep0(slot)?;
                    return Err(Erreur::Completion(cc));
                }
            }
        }
        let n = longueur.checked_sub(residu as usize).ok_or(Erreur::Refus("résidu plus long que la demande"))?;
        tampon.copier_vers(&mut lecture[..n]);
        Ok(n)
    }

    /// Repositionne la lecture de l'EP0 sur le prochain TRB à publier.
    fn reprendre_ep0(&mut self, slot: u8) -> Result<(), Erreur> {
        let (p, c) = self.slots[slot as usize].as_ref().ok_or(Erreur::Refus("slot"))?.ep0.reprise();
        self.commande_ok(Trb::set_tr_dequeue(p, c, slot, 1)).map(|_| ())
    }

    /// Retire un slot : arrêt des transferts en vol, Disable Slot, puis
    /// seulement restitution de la mémoire. Sans complétion de Disable Slot,
    /// rien ne prouve que le contrôleur a fini : la mémoire est abandonnée.
    pub fn desactiver(&mut self, slot: u8) -> Result<(), Erreur> {
        let s = slot as usize;
        let Some(sl) = self.slots.get(s).and_then(|x| x.as_ref()) else {
            return Err(Erreur::Refus("slot inconnu"));
        };
        let mut vols = [0u8; MAX_EP];
        for (v, e) in vols.iter_mut().zip(sl.eps.iter().flatten()) {
            if matches!(e.etat, EtatEp::EnVol(..)) {
                *v = e.desc.dci();
            }
        }
        for dci in vols.into_iter().filter(|&d| d != 0) {
            // Un endpoint déjà arrêté par la perte de l'appareil refuse
            // l'arrêt : sans importance, le slot entier va disparaître.
            if let Err(e) = self.commande(Trb::stop_endpoint(slot, dci)) {
                self.slots[s] = None;
                self.slots_perdus += 1;
                return Err(e);
            }
        }
        let r = self.commande_ok(Trb::disable_slot(slot));
        let sl = self.slots[s].take();
        if let Err(e) = r {
            self.slots_perdus += 1;
            return Err(e);
        }
        self.dcbaa.ecrire64(s * 8, 0);
        self.hw.barriere();
        if let Some(sl) = sl {
            for e in sl.eps.into_iter().flatten() {
                self.cadres_ep.rendre((e.anneau.mem, e.tampon));
            }
            self.cadres.rendre(Cadres { sortie: sl.sortie, entree: sl.entree, tampon: sl.tampon, ep0: sl.ep0.mem });
        }
        Ok(())
    }

    /// Énumère et configure le périphérique d'un port racine (§4.3).
    pub fn enumerer(&mut self, port: u8) -> Result<Peripherique, Erreur> {
        let vitesse = self.preparer_port(port)?;
        let mut p = self.ouvrir(Place { port, vitesse, ..Default::default() })?;
        if let Err(e) = self.configurer(p.slot, p.config.valeur) {
            let _ = self.desactiver(p.slot);
            return Err(e);
        }
        p.etat_slot = self.etat_slot(p.slot);
        Ok(p)
    }

    /// Adresse l'appareil déjà réinitialisé de `place` et lit ses
    /// descripteurs. Il n'est pas configuré : aucun de ses endpoints ne
    /// fonctionne, il ne peut donc encore rien envoyer.
    pub fn ouvrir(&mut self, place: Place) -> Result<Peripherique, Erreur> {
        let e = self.commande(Trb::enable_slot())?;
        match e.cc() {
            trb::CC_SUCCES => {}
            trb::CC_PLUS_DE_SLOT => return Err(Erreur::Refus("budget d'adresses épuisé")),
            cc => return Err(Erreur::Completion(cc)),
        }
        let slot = e.slot();
        if slot == 0 || slot as usize > MAX_SLOTS || slot > self.bilan.slots_actives || self.slots[slot as usize].is_some() {
            self.anomalies.dernier = e;
            return Err(Erreur::Refus("Slot ID rendu hors plage"));
        }
        match self.adresser_et_lire(place, slot) {
            Ok(p) => Ok(p),
            Err(x) => {
                if self.slots[slot as usize].is_some() {
                    self.desactiver(slot)?;
                }
                Err(x)
            }
        }
    }

    fn adresser_et_lire(&mut self, place: Place, slot: u8) -> Result<Peripherique, Erreur> {
        let g = self.g;
        let vitesse = place.vitesse;
        let c = match self.cadres.prendre() {
            Some(c) => c,
            None => Cadres {
                sortie: self.dma(g.sortie(), 64)?,
                entree: self.dma(g.entree(), 64)?,
                tampon: self.dma(TAMPON_CONTROLE, 64)?,
                ep0: self.dma(TRB_PAR_SEGMENT * 16, 64)?,
            },
        };
        let Cadres { sortie, entree, tampon, .. } = c;
        sortie.effacer();
        let ep0 = Producteur::sur(c.ep0);
        let mut mps0: u16 = match vitesse {
            LOW | FULL => 8,
            HIGH => 64,
            _ => 512,
        };
        let (deq, dcs) = ep0.reprise();
        contexte::adresser(g, &entree, place.port, vitesse, place.route, place.tt, mps0, deq, dcs);
        self.dcbaa.ecrire64(slot as usize * 8, sortie.iova);
        self.slots[slot as usize] = Some(Slot { place, sortie, entree, tampon, ep0, eps: [const { None }; MAX_EP] });
        self.hw.barriere();
        self.commande_ok(Trb::address_device(entree.iova, slot, false))?;
        if contexte::etat_slot(&sortie) != 2 {
            return Err(Erreur::Refus("slot non adressé après Address Device"));
        }

        // Huit premiers octets : bMaxPacketSize0 réel.
        let mut d = [0u8; 18];
        let n = self.controle(slot, usb::get_descriptor(usb::DESC_DEVICE, 0, 8), &mut d)?;
        if n < 8 || d[1] != usb::DESC_DEVICE {
            return Err(Erreur::Refus("descripteur Device (8 octets)"));
        }
        let partiel = usb::Device { mps0: d[7], ..Default::default() };
        let reel = usb::mps0_effectif(&partiel, vitesse == SUPER).ok_or(Erreur::Refus("bMaxPacketSize0"))?;
        if reel != mps0 {
            contexte::evaluer_mps0(g, &entree, reel);
            self.commande_ok(Trb::evaluate_context(entree.iova, slot))?;
            mps0 = reel;
        }
        let n = self.controle(slot, usb::get_descriptor(usb::DESC_DEVICE, 0, 18), &mut d)?;
        let device = usb::device(&d[..n]).ok_or(Erreur::Refus("descripteur Device"))?;

        let mut c = [0u8; TAMPON_CONTROLE];
        let n = self.controle(slot, usb::get_descriptor(usb::DESC_CONFIG, 0, 9), &mut c)?;
        let tete = usb::configuration(&c[..n]).ok_or(Erreur::Refus("en-tête Configuration"))?;
        let total = tete.longueur_totale as usize;
        if !(9..=TAMPON_CONTROLE).contains(&total) {
            return Err(Erreur::Refus("longueur de Configuration"));
        }
        let n = self.controle(slot, usb::get_descriptor(usb::DESC_CONFIG, 0, total as u16), &mut c)?;
        let config = usb::configuration(&c[..n]).ok_or(Erreur::Refus("descripteur Configuration"))?;
        // L'appareil peut répondre autre chose la seconde fois : seule la
        // réponse complète, relue ici, fait foi.
        let interfaces = usb::interfaces(&c[..n], vitesse).ok_or(Erreur::Refus("interfaces ou endpoints incohérents"))?;
        let uas = usb::uas(&c[..n], vitesse).filter(|_| vitesse != SUPER || self.cap.flux);
        if config.valeur == 0 {
            return Err(Erreur::Refus("bConfigurationValue nul"));
        }

        Ok(Peripherique {
            port: place.port,
            vitesse,
            slot,
            adresse: contexte::adresse_usb(&sortie),
            etat_slot: contexte::etat_slot(&sortie),
            mps0,
            device,
            config,
            interfaces,
            uas,
            lus_config: n as u16,
        })
    }

    fn contextes(&self, slot: u8) -> Result<(Dma, Dma), Erreur> {
        self.slots.get(slot as usize).and_then(|x| x.as_ref()).map(|s| (s.entree, s.sortie)).ok_or(Erreur::Refus("slot inconnu"))
    }

    /// Configure Endpoint (slot seul), puis SET_CONFIGURATION. Les endpoints
    /// restent fermés jusqu'à [`Self::ouvrir_endpoint`].
    pub fn configurer(&mut self, slot: u8, valeur: u8) -> Result<(), Erreur> {
        let (entree, sortie) = self.contextes(slot)?;
        contexte::reprendre_slot(self.g, &entree, &sortie, 0, 1);
        self.commande_ok(Trb::configure_endpoint(entree.iova, slot))?;
        self.controle(slot, usb::set_configuration(valeur), &mut []).map(|_| ())
    }

    pub fn choisir_alternative(&mut self, slot: u8, interface: u8, alternative: u8) -> Result<(), Erreur> {
        self.controle(slot, usb::set_interface(interface, alternative), &mut []).map(|_| ())
    }

    /// Déclare le slot comme hub auprès du contrôleur.
    pub fn declarer_hub(&mut self, slot: u8, ports: u8, ttt: u8) -> Result<(), Erreur> {
        let (entree, sortie) = self.contextes(slot)?;
        contexte::reprendre_slot(self.g, &entree, &sortie, 0, (sortie.lire32(0) >> 27) as u8);
        contexte::marquer_hub(self.g, &entree, ports, ttt);
        self.commande_ok(Trb::configure_endpoint(entree.iova, slot)).map(|_| ())
    }

    /// Ouvre un seul endpoint Bulk ou Interrupt, avec son anneau et son
    /// tampon propres.
    pub fn ouvrir_endpoint(&mut self, slot: u8, desc: &usb::Endpoint) -> Result<(), Erreur> {
        let dci = desc.dci();
        if !(2..=31).contains(&dci) || !matches!(desc.type_, usb::EP_BULK | usb::EP_INTERRUPT) {
            return Err(Erreur::Refus("endpoint non pris en charge"));
        }
        let (entree, sortie) = self.contextes(slot)?;
        let sl = self.slots[slot as usize].as_mut().ok_or(Erreur::Refus("slot inconnu"))?;
        if sl.ep(dci).is_some() {
            return Err(Erreur::Refus("endpoint déjà ouvert"));
        }
        let vitesse = sl.place.vitesse;
        let place = sl.eps.iter().position(|e| e.is_none()).ok_or(Erreur::Refus("trop d'endpoints"))?;
        let a_flux = desc.flux != 0 && self.cap.flux;
        let (mem, tampon) = match self.cadres_ep.prendre() {
            Some(c) => c,
            None => {
                let page = self.dma(TRB_PAR_SEGMENT * 16, 4096)?;
                (Dma { octets: page.octets - FLUX_OCTETS, ..page }, self.dma(TAMPON_EP, 4096)?)
            }
        };
        let anneau = Producteur::sur(mem);
        tampon.effacer();
        contexte::reprendre_slot(self.g, &entree, &sortie, 1 << dci, dci.max((sortie.lire32(0) >> 27) as u8));
        let (deq, dcs) = anneau.reprise();
        if a_flux {
            // Tableau des flux, dans la page de l'anneau et après lui.
            // Sûreté : ces octets ont été retirés à l'anneau de la même page.
            let t = Dma { iova: mem.iova + mem.octets as u64, ptr: unsafe { mem.ptr.add(mem.octets) }, octets: FLUX_OCTETS };
            t.effacer();
            t.ecrire64(16, deq | 1 << 1 | dcs as u64);
            contexte::endpoint_a_flux(self.g, &entree, desc, vitesse, t.iova);
        } else {
            contexte::endpoint(self.g, &entree, desc, vitesse, deq, dcs);
        }
        // Inscrit avant la commande : quelle qu'en soit l'issue, la mémoire
        // suit désormais le sort du slot.
        if let Some(sl) = self.slots[slot as usize].as_mut() {
            sl.eps[place] = Some(Ep { desc: *desc, anneau, tampon, etat: EtatEp::Libre, a_flux });
        }
        self.hw.barriere();
        self.commande_ok(Trb::configure_endpoint(entree.iova, slot)).map(|_| ())
    }

    fn ep(&mut self, slot: u8, dci: u8) -> Result<&mut Ep, Erreur> {
        self.slots.get_mut(slot as usize).and_then(|x| x.as_mut()).and_then(|s| s.ep(dci)).ok_or(Erreur::Refus("endpoint fermé"))
    }

    /// Publie un transfert sur un endpoint au repos : un seul à la fois.
    /// `sortie` porte les octets à émettre, `longueur` les octets attendus.
    fn publier(&mut self, slot: u8, dci: u8, sortie: Option<&[u8]>, longueur: usize) -> Result<(), Erreur> {
        let ep = self.ep(slot, dci)?;
        if ep.etat != EtatEp::Libre {
            return Err(Erreur::Refus("endpoint occupé"));
        }
        if longueur > TAMPON_EP || ep.desc.entrant() == sortie.is_some() {
            return Err(Erreur::Refus("longueur ou sens du transfert"));
        }
        match sortie {
            Some(d) => ep.tampon.copier_depuis(d),
            None => ep.tampon.effacer(),
        }
        let t = Trb::normal(ep.tampon.iova, longueur as u32);
        // L'emprunt de l'anneau et celui du matériel sont disjoints.
        let s = self.slots[slot as usize].as_mut().and_then(|s| s.ep(dci)).ok_or(Erreur::Refus("endpoint fermé"))?;
        let trb = s.anneau.pousser(&mut self.hw, t);
        s.etat = EtatEp::EnVol(trb, longueur as u32);
        let flux = (s.a_flux as u32) << 16;
        self.hw.ecrire32(self.db + 4 * slot as u32, dci as u32 | flux);
        Ok(())
    }
    pub fn recevoir(&mut self, slot: u8, dci: u8, longueur: usize) -> Result<(), Erreur> {
        self.publier(slot, dci, None, longueur)
    }
    pub fn emettre(&mut self, slot: u8, dci: u8, octets: &[u8]) -> Result<(), Erreur> {
        self.publier(slot, dci, Some(octets), octets.len())
    }

    /// Résultat du transfert, ou `None` tant qu'il est en vol. Après une
    /// erreur, l'endpoint demande [`Self::relancer`].
    pub fn recolter(&mut self, slot: u8, dci: u8, lecture: &mut [u8]) -> Option<Result<usize, Erreur>> {
        let ep = match self.ep(slot, dci) {
            Ok(e) => e,
            Err(e) => return Some(Err(e)),
        };
        let (cc, n) = match ep.etat {
            EtatEp::EnVol(..) => return None,
            EtatEp::Libre => return Some(Err(Erreur::Refus("aucun transfert"))),
            EtatEp::Fini(cc, n) => (cc, n as usize),
        };
        ep.etat = EtatEp::Libre;
        Some(match cc {
            trb::CC_SUCCES | trb::CC_PAQUET_COURT => {
                if !ep.desc.entrant() {
                    Ok(n)
                } else if n > lecture.len() {
                    Err(Erreur::Refus("tampon de lecture trop court"))
                } else {
                    ep.tampon.copier_vers(&mut lecture[..n]);
                    Ok(n)
                }
            }
            trb::CC_STALL => Err(Erreur::Stall),
            cc => Err(Erreur::Completion(cc)),
        })
    }

    /// Efface le tampon d'un endpoint au repos.
    pub fn oublier(&mut self, slot: u8, dci: u8) -> Result<(), Erreur> {
        let ep = self.ep(slot, dci)?;
        if matches!(ep.etat, EtatEp::EnVol(..)) {
            return Err(Erreur::Refus("endpoint occupé"));
        }
        ep.tampon.effacer();
        Ok(())
    }

    /// Rend un endpoint au repos, quel que soit son état : transfert annulé,
    /// Stall ou erreur de transaction. Le tampon n'est plus lu ni écrit au
    /// retour. `rearmer` efface aussi l'arrêt côté appareil.
    pub fn relancer(&mut self, slot: u8, dci: u8, rearmer: bool) -> Result<(), Erreur> {
        let (_, sortie) = self.contextes(slot)?;
        if self.ep(slot, dci)?.a_flux {
            // Un support UAS dont un transfert échoue est retiré, jamais repris.
            return Err(Erreur::Refus("endpoint à flux arrêté"));
        }
        let adresse = self.ep(slot, dci)?.desc.adresse;
        // Trois tours : l'endpoint peut s'arrêter seul entre lecture et commande.
        for _ in 0..3 {
            let e = match contexte::etat_ep(self.g, &sortie, dci) {
                1 => self.commande(Trb::stop_endpoint(slot, dci))?,
                2 => self.commande(Trb::reset_endpoint(slot, dci))?,
                _ => break,
            };
            if !matches!(e.cc(), trb::CC_SUCCES | trb::CC_ETAT_CONTEXTE) {
                return Err(Erreur::Completion(e.cc()));
            }
        }
        let ep = self.ep(slot, dci)?;
        let (p, c) = ep.anneau.reprise();
        self.commande_ok(Trb::set_tr_dequeue(p, c, slot, dci))?;
        self.ep(slot, dci)?.etat = EtatEp::Libre;
        if rearmer {
            self.controle(slot, usb::clear_halt(adresse), &mut [])?;
        }
        Ok(())
    }

    /// Attend la fin d'un transfert ; au-delà du délai, il est annulé.
    pub fn attendre_transfert(&mut self, slot: u8, dci: u8, lecture: &mut [u8], delai: u32) -> Result<usize, Erreur> {
        let mut t = 0;
        loop {
            self.pomper()?;
            if let Some(r) = self.recolter(slot, dci, lecture) {
                return r;
            }
            if t >= delai {
                self.relancer(slot, dci, false)?;
                return Err(Erreur::Delai("transfert"));
            }
            self.hw.attendre_us(PAS);
            t += PAS;
        }
    }

    /// Arrête le contrôleur (R/S = 0) et attend HCH. Les structures restent
    /// en place : le contrôleur n'y accède plus une fois arrêté.
    pub fn arreter(&mut self) -> Result<(), Erreur> {
        let c = self.hw.lire32(self.op + USBCMD);
        self.hw.ecrire32(self.op + USBCMD, c & !(CMD_RS | CMD_INTE));
        let op = self.op;
        attendre(&mut self.hw, D_ARRET, |h| h.lire32(op + USBSTS) & STS_HCH != 0)
            .map(|_| ())
            .ok_or(Erreur::Delai("arrêt final (HCH)"))
    }

    /// Port et vitesse d'un slot actif.
    pub fn slot_info(&self, slot: u8) -> Option<(u8, u8)> {
        self.place(slot).map(|p| (p.port, p.vitesse))
    }
    pub fn place(&self, slot: u8) -> Option<Place> {
        self.slots.get(slot as usize)?.as_ref().map(|s| s.place)
    }
    /// Slot branché sur ce port : port racine si `parent` est nul, sinon port
    /// du hub de ce slot.
    pub fn occupant(&self, parent: u8, port: u8) -> Option<u8> {
        (1..=MAX_SLOTS as u8).find(|&s| self.place(s).is_some_and(|p| p.parent == parent && if parent == 0 { p.port == port } else { p.port_parent == port }))
    }
    pub fn etat_slot(&self, slot: u8) -> u8 {
        self.slots.get(slot as usize).and_then(|x| x.as_ref()).map_or(0, |s| contexte::etat_slot(&s.sortie))
    }

    /// Accès réservé aux tests : contexte d'entrée d'un slot.
    pub fn entree(&self, slot: u8) -> Option<Dma> {
        self.slots.get(slot as usize)?.as_ref().map(|s| s.entree)
    }
}
