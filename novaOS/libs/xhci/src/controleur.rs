// SPDX-License-Identifier: MIT
//! Automates du contrôleur : initialisation (§4.2), commandes (§4.6),
//! préparation de port (§4.3.1), adressage et transferts de contrôle
//! (§4.3.2 à §4.3.5, §4.11.2.2). Fonctionnement par scrutation : le lot 1
//! n'emploie aucune interruption.
use crate::anneau::{Evenements, Producteur, TRB_PAR_SEGMENT};
use crate::contexte::{self, Geometrie};
use crate::memoire::{Dma, Materiel};
use crate::registres::*;
use crate::trb::{self, Trb};
use crate::usb;
use crate::Erreur;

/// Slots gérés par cette incarnation (CONFIG.MaxSlotsEn plafonné).
pub const MAX_SLOTS: usize = 16;
/// Plages Supported Protocol retenues.
pub const MAX_PROTOCOLES: usize = 4;
/// Pages scratchpad acceptées.
pub const MAX_SCRATCHPAD: usize = 64;
/// Tampon de transfert de contrôle par slot.
pub const TAMPON_CONTROLE: usize = 1024;

// Délais (µs).
const D_ARRET: u32 = 100_000;
const D_RESET: u32 = 1_000_000;
const D_LEGACY: u32 = 1_000_000;
const D_DEMARRAGE: u32 = 100_000;
const D_COMMANDE: u32 = 1_000_000;
const D_PORT: u32 = 500_000;
const D_CONTROLE: u32 = 5_000_000;
const PAS: u32 = 10;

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

struct Slot {
    port: u8,
    vitesse: u8,
    sortie: Dma,
    entree: Dma,
    tampon: Dma,
    ep0: Producteur,
}

/// Périphérique énuméré.
#[derive(Clone, Copy, Debug, Default)]
pub struct Peripherique {
    pub port: u8,
    pub vitesse: u8,
    pub slot: u8,
    pub adresse: u8,
    pub etat_slot: u8,
    pub mps0: u16,
    pub device: usb::Device,
    pub config: usb::Configuration,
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
    /// Ports signalés par un Port Status Change Event (bit n = port n).
    pub changements: u64,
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
        hw.ecrire32(ir + IMOD, 0);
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
                let s = t.slot() as usize;
                t.endpoint() == 1 && s >= 1 && s <= MAX_SLOTS && self.slots[s].as_ref().is_some_and(|x| x.ep0.contient(t.ptr()))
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
        let e = self.attendre_evenement(D_COMMANDE, "complétion de commande", |e| {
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
        for p in 1..=self.cap.max_ports.min(63) {
            if self.portsc(p) & PS_CCS != 0 {
                m |= 1 << p;
            }
        }
        m
    }

    fn acquitter_port(&mut self, port: u8) {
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
            return Err(Erreur::Refus("contrôle OUT avec données : hors lot 1"));
        }
        if longueur > TAMPON_CONTROLE || longueur > lecture.len() {
            return Err(Erreur::Refus("longueur de contrôle"));
        }
        let s = slot as usize;
        let Some(sl) = self.slots.get_mut(s).and_then(|x| x.as_mut()) else {
            return Err(Erreur::Refus("slot inconnu"));
        };
        let tampon = sl.tampon;
        let trt = if longueur == 0 { 0 } else { 3 };
        sl.ep0.pousser(&mut self.hw, Trb::setup(paquet, trt));
        let donnees = if longueur > 0 {
            Some(sl.ep0.pousser(&mut self.hw, Trb::data(tampon.iova, longueur as u32, true)))
        } else {
            None
        };
        let statut = sl.ep0.pousser(&mut self.hw, Trb::status(longueur == 0));
        self.hw.ecrire32(self.db + 4 * slot as u32, 1);

        let mut residu = 0u32;
        loop {
            let r = self.attendre_evenement(D_CONTROLE, "transfert de contrôle", |e| {
                e.type_() == trb::EV_TRANSFERT && e.slot() == slot && (e.ptr() == statut || Some(e.ptr()) == donnees)
            });
            let e = match r {
                Ok(e) => e,
                Err(Erreur::Delai(n)) => {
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
        let n = longueur.saturating_sub(residu as usize);
        tampon.copier_vers(&mut lecture[..n]);
        Ok(n)
    }

    /// Repositionne la lecture de l'EP0 sur le prochain TRB à publier.
    fn reprendre_ep0(&mut self, slot: u8) -> Result<(), Erreur> {
        let (p, c) = self.slots[slot as usize].as_ref().ok_or(Erreur::Refus("slot"))?.ep0.reprise();
        self.commande_ok(Trb::set_tr_dequeue(p, c, slot, 1)).map(|_| ())
    }

    /// Libère un slot : Disable Slot puis effacement de l'entrée DCBAA.
    pub fn desactiver(&mut self, slot: u8) -> Result<(), Erreur> {
        let r = self.commande_ok(Trb::disable_slot(slot));
        self.dcbaa.ecrire64(slot as usize * 8, 0);
        self.slots[slot as usize] = None;
        r.map(|_| ())
    }

    /// Énumère le périphérique d'un port (§4.3) : reset de port, Enable
    /// Slot, Address Device, descripteurs Device et Configuration,
    /// Configure Endpoint (slot seul), SET_CONFIGURATION.
    pub fn enumerer(&mut self, port: u8) -> Result<Peripherique, Erreur> {
        let vitesse = self.preparer_port(port)?;
        let e = self.commande_ok(Trb::enable_slot())?;
        let slot = e.slot();
        if slot == 0 || slot as usize > MAX_SLOTS || slot > self.bilan.slots_actives || self.slots[slot as usize].is_some() {
            self.anomalies.dernier = e;
            return Err(Erreur::Refus("Slot ID rendu hors plage"));
        }
        match self.adresser_et_lire(port, vitesse, slot) {
            Ok(p) => Ok(p),
            Err(x) => {
                let _ = self.desactiver(slot);
                Err(x)
            }
        }
    }

    fn adresser_et_lire(&mut self, port: u8, vitesse: u8, slot: u8) -> Result<Peripherique, Erreur> {
        let g = self.g;
        let sortie = self.dma(g.sortie(), 64)?;
        let entree = self.dma(g.entree(), 64)?;
        let tampon = self.dma(TAMPON_CONTROLE, 64)?;
        let ep0 = Producteur::neuf(&mut self.hw, TRB_PAR_SEGMENT)?;
        let mut mps0: u16 = match vitesse {
            LOW | FULL => 8,
            HIGH => 64,
            _ => 512,
        };
        let (deq, dcs) = ep0.reprise();
        contexte::adresser(g, &entree, port, vitesse, 0, mps0, deq, dcs);
        self.dcbaa.ecrire64(slot as usize * 8, sortie.iova);
        self.slots[slot as usize] = Some(Slot { port, vitesse, sortie, entree, tampon, ep0 });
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
        let total = (tete.longueur_totale as usize).clamp(9, TAMPON_CONTROLE);
        let n = self.controle(slot, usb::get_descriptor(usb::DESC_CONFIG, 0, total as u16), &mut c)?;
        let config = usb::configuration(&c[..n]).ok_or(Erreur::Refus("descripteur Configuration"))?;

        // Configure Endpoint, slot seul (Context Entries = 1) : passage à
        // l'état Configured sans endpoint supplémentaire (lot 1).
        let ctx = g.t;
        entree.ecrire32(0, 0);
        entree.ecrire32(4, 0b1);
        for k in (0..ctx).step_by(4) {
            let v = sortie.lire32(k);
            entree.ecrire32(ctx + k, v);
        }
        let s0 = entree.lire32(ctx);
        entree.ecrire32(ctx, (s0 & 0x07ff_ffff) | 1 << 27);
        entree.ecrire32(ctx + 12, 0); // champs de sortie remis à zéro
        self.commande_ok(Trb::configure_endpoint(entree.iova, slot))?;
        self.controle(slot, usb::set_configuration(config.valeur), &mut [])?;

        Ok(Peripherique {
            port,
            vitesse,
            slot,
            adresse: contexte::adresse_usb(&sortie),
            etat_slot: contexte::etat_slot(&sortie),
            mps0,
            device,
            config,
            lus_config: n as u16,
        })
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
        self.slots.get(slot as usize)?.as_ref().map(|s| (s.port, s.vitesse))
    }

    /// Accès réservé aux tests : contexte d'entrée d'un slot.
    pub fn entree(&self, slot: u8) -> Option<Dma> {
        self.slots.get(slot as usize)?.as_ref().map(|s| s.entree)
    }
}
