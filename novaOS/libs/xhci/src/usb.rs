// SPDX-License-Identifier: MIT
//! Requêtes standard USB 2.0 (§9.4) et lecture vérifiée des descripteurs.

pub const GET_DESCRIPTOR: u8 = 6;
pub const SET_CONFIGURATION: u8 = 9;
pub const DESC_DEVICE: u8 = 1;
pub const DESC_CONFIG: u8 = 2;
pub const DESC_INTERFACE: u8 = 4;
pub const DESC_ENDPOINT: u8 = 5;

pub fn get_descriptor(type_: u8, index: u8, longueur: u16) -> [u8; 8] {
    let l = longueur.to_le_bytes();
    [0x80, GET_DESCRIPTOR, index, type_, 0, 0, l[0], l[1]]
}

pub fn set_configuration(valeur: u8) -> [u8; 8] {
    [0x00, SET_CONFIGURATION, valeur, 0, 0, 0, 0, 0]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub bcd_usb: u16,
    pub classe: u8,
    pub sous_classe: u8,
    pub protocole: u8,
    pub mps0: u8,
    pub vid: u16,
    pub pid: u16,
    pub bcd_device: u16,
    pub nb_configurations: u8,
}

pub fn device(b: &[u8]) -> Option<Device> {
    if b.len() < 18 || b[0] < 18 || b[1] != DESC_DEVICE {
        return None;
    }
    let u = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    Some(Device {
        bcd_usb: u(2),
        classe: b[4],
        sous_classe: b[5],
        protocole: b[6],
        mps0: b[7],
        vid: u(8),
        pid: u(10),
        bcd_device: u(12),
        nb_configurations: b[17],
    })
}

/// Taille de paquet EP0 effective : en SuperSpeed bMaxPacketSize0 est un
/// exposant (§9.6.1 USB 3.2).
pub fn mps0_effectif(d: &Device, super_: bool) -> Option<u16> {
    if super_ {
        (d.mps0 == 9).then_some(512)
    } else {
        matches!(d.mps0, 8 | 16 | 32 | 64).then_some(d.mps0 as u16)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Configuration {
    pub longueur_totale: u16,
    pub nb_interfaces: u8,
    pub valeur: u8,
    pub attributs: u8,
    pub puissance: u8,
    /// Première interface (alternative 0).
    pub classe_if: u8,
    pub sous_classe_if: u8,
    pub protocole_if: u8,
    pub nb_endpoints: u8,
}

/// Analyse une configuration complète, en vérifiant chaque longueur.
pub fn configuration(b: &[u8]) -> Option<Configuration> {
    if b.len() < 9 || b[0] < 9 || b[1] != DESC_CONFIG {
        return None;
    }
    let total = u16::from_le_bytes([b[2], b[3]]);
    let mut c = Configuration {
        longueur_totale: total,
        nb_interfaces: b[4],
        valeur: b[5],
        attributs: b[7],
        puissance: b[8],
        ..Default::default()
    };
    let fin = (total as usize).min(b.len());
    let mut o = b[0] as usize;
    let mut premiere = true;
    while o + 2 <= fin {
        let l = b[o] as usize;
        if l < 2 || o + l > fin {
            return None;
        }
        if b[o + 1] == DESC_INTERFACE && l >= 9 && premiere && b[o + 3] == 0 {
            c.classe_if = b[o + 5];
            c.sous_classe_if = b[o + 6];
            c.protocole_if = b[o + 7];
            premiere = false;
        }
        if b[o + 1] == DESC_ENDPOINT && l >= 7 {
            c.nb_endpoints += 1;
        }
        o += l;
    }
    Some(c)
}

// --- Interfaces et endpoints -------------------------------------------------

pub const MAX_INTERFACES: usize = 4;
pub const MAX_ENDPOINTS: usize = 4;
pub const EP_BULK: u8 = 2;
pub const EP_INTERRUPT: u8 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Endpoint {
    /// bEndpointAddress : numéro 1 à 15, bit 7 pour IN.
    pub adresse: u8,
    /// Type de transfert (bits 1:0 de bmAttributes).
    pub type_: u8,
    /// Taille de paquet, sans les bits de transactions supplémentaires.
    pub mps: u16,
    /// Transactions supplémentaires (USB 2) ou rafale (USB 3), moins un.
    pub rafale: u8,
    pub intervalle: u8,
    /// Flux annoncés en USB 3 : exposant, zéro sans flux.
    pub flux: u8,
}
impl Endpoint {
    pub fn entrant(&self) -> bool {
        self.adresse & 0x80 != 0
    }
    /// Device Context Index (§4.5.1), entre 2 et 31.
    pub fn dci(&self) -> u8 {
        (self.adresse & 0xf) * 2 + self.entrant() as u8
    }
}

/// Interface en alternative 0. Les autres alternatives ne sont jamais choisies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interface {
    pub numero: u8,
    pub classe: u8,
    pub sous_classe: u8,
    pub protocole: u8,
    /// Octets du descripteur de rapport HID annoncé, ou zéro.
    pub rapport: u16,
    /// Carte à puce qui échange des commandes entières (CCID 1.1 §5.1, dwFeatures).
    pub apdu: bool,
    pub endpoints: [Endpoint; MAX_ENDPOINTS],
    pub nb: usize,
}
impl Interface {
    pub fn triplet(&self) -> (u8, u8, u8) {
        (self.classe, self.sous_classe, self.protocole)
    }
    /// Support Bulk-Only : exactement une entrée et une sortie Bulk.
    pub fn bot(&self) -> Option<Support> {
        match self.endpoints() {
            [a, b] if self.triplet() == SUPPORT_BOT && a.type_ == EP_BULK && b.type_ == EP_BULK && a.entrant() != b.entrant() => {
                let (e, s) = if a.entrant() { (*a, *b) } else { (*b, *a) };
                Some(Support { interface: self.numero, voies: [e, s, Endpoint::default(), Endpoint::default()], ..Default::default() })
            }
            _ => None,
        }
    }
    /// Candidate au rôle de clé de sécurité (CTAPHID, CTAP 2.1 §11.2) : une entrée puis une
    /// sortie Interrupt de 64 octets. Seul son descripteur de rapport le confirme.
    pub fn candidate_cle(&self) -> bool {
        let voies = |e: &Endpoint| e.type_ == EP_INTERRUPT && e.mps == 64;
        self.triplet() == HID_SANS_BOOT && (1..=RAPPORT_MAX).contains(&(self.rapport as usize))
            && matches!(self.endpoints(), [a, b] if voies(a) && voies(b) && a.entrant() != b.entrant())
    }
    /// Entrée et sortie Bulk d'une carte à puce, sans son endpoint d'annonces.
    pub fn carte(&self) -> Option<[Endpoint; 2]> {
        let voie = |entrant| self.endpoints().iter().copied().find(|e| e.type_ == EP_BULK && e.entrant() == entrant);
        if self.triplet() != (CLASSE_CARTE, 0, 0) || !self.apdu {
            return None;
        }
        Some([voie(true)?, voie(false)?])
    }
    pub fn endpoints(&self) -> &[Endpoint] {
        &self.endpoints[..self.nb]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Interfaces {
    pub liste: [Interface; MAX_INTERFACES],
    pub nb: usize,
}
impl Interfaces {
    pub fn liste(&self) -> &[Interface] {
        &self.liste[..self.nb]
    }
    pub fn carte(&self) -> Option<[Endpoint; 2]> {
        self.liste().iter().find_map(Interface::carte)
    }
}

/// Lit les interfaces d'une configuration complète. Tout ce qui est
/// incohérent fait refuser l'appareil entier : configuration tronquée,
/// endpoint sans interface, numéro 0, adresse ou interface en double, type
/// ou taille interdits à cette vitesse, capacités de NovaOS dépassées.
pub fn interfaces(b: &[u8], vitesse: u8) -> Option<Interfaces> {
    use crate::registres::{FULL, HIGH, LOW, SUPER};
    let c = configuration(b)?;
    if c.longueur_totale as usize != b.len() {
        return None;
    }
    let mut r = Interfaces::default();
    let mut courante: Option<usize> = None; // interface en alternative 0
    let mut vue = false; // une interface, quelle que soit l'alternative
    let mut adresses = 0u32;
    let mut o = b[0] as usize;
    while o < b.len() {
        // `configuration` a vérifié chaque longueur ; un reste d'un octet non.
        if o + 2 > b.len() {
            return None;
        }
        let d = &b[o..o + b[o] as usize];
        match d[1] {
            DESC_INTERFACE => {
                if d.len() < 9 {
                    return None;
                }
                vue = true;
                courante = None;
                if d[3] == 0 {
                    if r.nb == MAX_INTERFACES || r.liste().iter().any(|i| i.numero == d[2]) {
                        return None;
                    }
                    r.liste[r.nb] = Interface { numero: d[2], classe: d[5], sous_classe: d[6], protocole: d[7], ..Default::default() };
                    courante = Some(r.nb);
                    r.nb += 1;
                }
            }
            DESC_CCID if d.len() == 54 && courante.is_some_and(|i| r.liste[i].classe == CLASSE_CARTE) => {
                if let Some(i) = courante {
                    // Commandes courtes, ou courtes et longues.
                    r.liste[i].apdu = d[42] & 6 != 0;
                }
            }
            // Un seul descripteur de classe : son annonce tient en neuf octets.
            DESC_HID if d.len() >= 9 && d[6] == DESC_RAPPORT => {
                if let Some(i) = courante {
                    r.liste[i].rapport = u16::from_le_bytes([d[7], d[8]]);
                }
            }
            DESC_ENDPOINT => {
                if d.len() < 7 || !vue {
                    return None;
                }
                let Some(i) = courante else {
                    o += d.len();
                    continue;
                };
                let w = u16::from_le_bytes([d[4], d[5]]);
                let e = Endpoint { adresse: d[2] & 0x8f, type_: d[3] & 3, mps: w & 0x7ff, rafale: ((w >> 11) & 3) as u8, intervalle: d[6], flux: 0 };
                let i = &mut r.liste[i];
                let max = match (e.type_, vitesse) {
                    (EP_BULK, FULL) => 64,
                    (EP_BULK, HIGH) => 512,
                    (EP_BULK, SUPER) => 1024,
                    (EP_INTERRUPT, LOW) => 8,
                    (EP_INTERRUPT, FULL) => 64,
                    (EP_INTERRUPT, HIGH | SUPER) => 1024,
                    (0, _) | (EP_BULK, _) => return None,
                    _ => 1024, // isochrone : lu, jamais ouvert
                };
                let supplementaires = e.rafale != 0 && !(vitesse == HIGH && e.type_ != EP_BULK && e.rafale != 3);
                if d[2] & 0x70 != 0
                    || e.adresse & 0xf == 0
                    || adresses & 1 << e.dci() != 0
                    || e.mps == 0
                    || e.mps > max
                    || supplementaires
                    || (e.type_ == EP_INTERRUPT && e.intervalle == 0)
                    || i.nb == MAX_ENDPOINTS
                {
                    return None;
                }
                adresses |= 1 << e.dci();
                i.endpoints[i.nb] = e;
                i.nb += 1;
            }
            // Compagnon SuperSpeed : rafale de l'endpoint qui précède.
            0x30 if d.len() >= 6 => {
                if let Some(e) = courante.and_then(|i| {
                    let i = &mut r.liste[i];
                    i.endpoints[..i.nb].last_mut()
                }) {
                    if d[2] > 15 || vitesse != SUPER {
                        return None;
                    }
                    e.rafale = d[2];
                    if e.type_ == EP_BULK {
                        e.flux = d[3] & 0x1f;
                    }
                }
            }
            _ => {}
        }
        o += d.len();
    }
    (r.nb > 0 && r.nb == c.nb_interfaces as usize).then_some(r)
}

// --- Hubs (USB 2.0 §11.23 et §11.24, USB 3.2 §10.15 et §10.16) ------------------

pub const CLASSE_HUB: u8 = 9;
pub const PORT_RESET: u16 = 4;
pub const PORT_POWER: u16 = 8;
/// Une Route String n'a que quatre bits par niveau (§8.9 USB 3.2).
pub const MAX_PORTS_HUB: u8 = 15;

pub fn get_hub_descriptor(ss: bool) -> [u8; 8] {
    [0xa0, GET_DESCRIPTOR, 0, if ss { 0x2a } else { 0x29 }, 0, 0, 12, 0]
}
pub fn set_hub_depth(profondeur: u8) -> [u8; 8] {
    [0x20, 12, profondeur, 0, 0, 0, 0, 0]
}
/// État du hub (port 0) ou d'un port : état puis changements, 16 bits chacun.
pub fn get_status_hub(port: u8) -> [u8; 8] {
    [if port == 0 { 0xa0 } else { 0xa3 }, 0, 0, 0, port, 0, 4, 0]
}
pub fn port_feature(port: u8, feature: u16, poser: bool) -> [u8; 8] {
    let f = feature.to_le_bytes();
    [if port == 0 { 0x20 } else { 0x23 }, if poser { 3 } else { 1 }, f[0], f[1], port, 0, 0, 0]
}
/// GET_STATUS de l'appareil : bit 0, alimentation propre.
pub fn get_status_appareil() -> [u8; 8] {
    [0x80, 0, 0, 0, 0, 0, 2, 0]
}
pub fn clear_halt(adresse: u8) -> [u8; 8] {
    [0x02, 1, 0, 0, adresse, 0, 0, 0]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DescripteurHub {
    pub ports: u8,
    /// Délai d'alimentation d'un port, en millisecondes.
    pub delai_ms: u32,
    /// Temps de réflexion du TT (bits 6:5 de wHubCharacteristics).
    pub ttt: u8,
}
pub fn descripteur_hub(b: &[u8], ss: bool) -> Option<DescripteurHub> {
    let (type_, min) = if ss { (0x2a, 12) } else { (0x29, 7) };
    if b.len() < min || (b[0] as usize) < min || b[1] != type_ || b[2] == 0 || b[2] > MAX_PORTS_HUB {
        return None;
    }
    Some(DescripteurHub { ports: b[2], delai_ms: b[5] as u32 * 2, ttt: if ss { 0 } else { (b[3] >> 5) & 3 } })
}

// --- Stockage (Mass Storage Class 1.4) ------------------------------------------

pub const CLASSE_STOCKAGE: u8 = 8;
/// Commandes SCSI, transport Bulk-Only.
pub const SUPPORT_BOT: (u8, u8, u8) = (CLASSE_STOCKAGE, 6, 0x50);
/// Commandes SCSI, transport UAS.
pub const SUPPORT_UAS: (u8, u8, u8) = (CLASSE_STOCKAGE, 6, 0x62);
/// Pipe Usage Descriptor (UASP) : rôle de l'endpoint qui précède.
const DESC_ROLE: u8 = 0x24;

/// Voies d'un support : entrée et sortie de données, puis, en UAS, commandes
/// et états.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Support {
    pub interface: u8,
    pub alternative: u8,
    pub uas: bool,
    pub voies: [Endpoint; 4],
}
impl Support {
    pub fn voies(&self) -> &[Endpoint] {
        &self.voies[..if self.uas { 4 } else { 2 }]
    }
}

/// Première alternative UAS complète d'une configuration déjà admise par
/// [`interfaces`] : quatre endpoints Bulk, un par rôle, dans le bon sens, avec
/// des flux en USB 3. Une alternative incomplète est ignorée.
pub fn uas(b: &[u8], vitesse: u8) -> Option<Support> {
    use crate::registres::{HIGH, SUPER};
    let mps = match vitesse {
        HIGH => 512,
        SUPER => 1024,
        _ => return None,
    };
    // Rôles 1 à 4 de la norme : commandes, états, entrée, sortie.
    const VOIES: [(usize, bool); 4] = [(2, false), (3, true), (0, true), (1, false)];
    let complet = |s: &Support, vus: u8| {
        vus == 15 && s.voies.iter().enumerate().all(|(i, e)| {
            s.voies[..i].iter().all(|x| x.adresse != e.adresse) && (vitesse == HIGH || i == 2 || e.flux != 0)
        })
    };
    let mut s: Option<(Support, u8)> = None;
    let mut e: Option<Endpoint> = None;
    let mut o = 0;
    while o + 2 <= b.len() {
        let d = b.get(o..o + (b[o] as usize).max(2))?;
        o += d.len();
        match d[1] {
            DESC_INTERFACE if d.len() >= 9 => {
                if let Some((x, _)) = s.filter(|(x, v)| complet(x, *v)) {
                    return Some(x);
                }
                s = ((d[5], d[6], d[7]) == SUPPORT_UAS && d[4] == 4)
                    .then_some((Support { interface: d[2], alternative: d[3], uas: true, ..Default::default() }, 0));
                e = None;
            }
            DESC_ENDPOINT if d.len() >= 7 => {
                let x = Endpoint { adresse: d[2], type_: d[3] & 3, mps: u16::from_le_bytes([d[4], d[5]]), ..Default::default() };
                e = (x.type_ == EP_BULK && x.mps == mps && x.adresse & 0x70 == 0 && x.adresse & 0xf != 0).then_some(x);
            }
            0x30 if d.len() >= 6 && d[2] <= 15 => {
                if let Some(e) = e.as_mut() {
                    (e.rafale, e.flux) = (d[2], d[3] & 0x1f);
                }
            }
            DESC_ROLE if d.len() >= 4 => {
                if let (Some((s, vus)), Some(e)) = (s.as_mut(), e.take())
                    && let Some(&(v, entrant)) = VOIES.get((d[2] as usize).wrapping_sub(1))
                    && e.entrant() == entrant
                    && *vus & 1 << v == 0
                {
                    s.voies[v] = e;
                    *vus |= 1 << v;
                }
            }
            _ => {}
        }
    }
    s.filter(|(x, v)| complet(x, *v)).map(|(x, _)| x)
}
pub fn set_interface(interface: u8, alternative: u8) -> [u8; 8] {
    [0x01, 11, alternative, 0, interface, 0, 0, 0]
}

// --- Clavier Boot (HID 1.11, annexe B) -----------------------------------------

pub const CLAVIER_BOOT: (u8, u8, u8) = (3, 1, 1);
pub fn set_protocol_boot(interface: u8) -> [u8; 8] {
    [0x21, 0x0b, 0, 0, interface, 0, 0, 0]
}
pub fn set_idle(interface: u8) -> [u8; 8] {
    [0x21, 0x0a, 0, 0, interface, 0, 0, 0]
}

// --- Clé de sécurité FIDO (HID 1.11 §6.2.2, CTAP 2.1 §11.2.8.2) -------------------

pub const HID_SANS_BOOT: (u8, u8, u8) = (3, 0, 0);
const DESC_HID: u8 = 0x21;
/// Carte à puce : même numéro de descripteur, autre longueur.
const CLASSE_CARTE: u8 = 0x0b;
const DESC_CCID: u8 = 0x21;
const DESC_RAPPORT: u8 = 0x22;
/// Celui d'une clé de sécurité tient en une quarantaine d'octets.
pub const RAPPORT_MAX: usize = 256;

pub fn get_rapport_hid(interface: u8, longueur: u16) -> [u8; 8] {
    let l = longueur.to_le_bytes();
    [0x81, GET_DESCRIPTOR, 0, DESC_RAPPORT, interface, 0, l[0], l[1]]
}
/// Vrai si le descripteur entier ne décrit qu'une clé FIDO : une seule collection
/// d'application, d'usage 1 sur la page F1D0.
pub fn rapport_fido(b: &[u8]) -> bool {
    let (mut page, mut usage, mut profondeur, mut vues) = (0u32, 0u32, 0u32, 0u32);
    let mut o = 0;
    while o < b.len() {
        // Un élément long (0xFE) n'a pas d'usage défini par la norme.
        let n = [0, 1, 2, 4][(b[o] & 3) as usize];
        let Some(d) = b.get(o + 1..o + 1 + n).filter(|_| b[o] != 0xfe) else { return false };
        let v = d.iter().rev().fold(0u32, |v, &x| v << 8 | x as u32);
        match b[o] & 0xfc {
            0x04 => page = v,
            0x08 if n == 4 => (page, usage) = (v >> 16, v & 0xffff),
            0x08 => usage = v,
            0xa0 => {
                if profondeur == 0 {
                    vues += 1;
                    if (page, usage, v) != (0xf1d0, 1, 1) {
                        return false;
                    }
                }
                profondeur += 1;
            }
            0xc0 => match profondeur.checked_sub(1) {
                Some(p) => profondeur = p,
                None => return false,
            },
            _ => {}
        }
        o += 1 + n;
    }
    profondeur == 0 && vues == 1
}

pub fn nom_classe(c: u8) -> &'static str {
    match c {
        0x01 => "audio",
        0x02 => "communication",
        0x03 => "HID",
        0x07 => "imprimante",
        0x08 => "stockage de masse",
        0x09 => "hub",
        0x0a => "CDC données",
        0x0e => "vidéo",
        0xe0 => "sans fil",
        0xef => "divers",
        0xff => "propriétaire",
        _ => "?",
    }
}
