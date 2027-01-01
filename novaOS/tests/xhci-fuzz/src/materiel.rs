// SPDX-License-Identifier: MIT
//! Contrôleur xHCI simulé, honnête, et appareils qui répondent ce que l'entrée décide.
//!
//! Le contrôleur vérifie ce que le pilote lui confie : une adresse hors des pages accordées,
//! un TRB mal formé ou une sonnette sur un endpoint fermé est un défaut du pilote.
use crate::disque::{Disque, Suite, S};
use crate::monde::Entree;
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard};
use xhci::trb::{self, Trb};

pub const IOVA0: u64 = 0x4000_0000;
const PAGES: usize = 512;
const CAPLEN: u32 = 0x40;
const DBOFF: u32 = 0x2000;
const RTSOFF: u32 = 0x3000;
const XECP: u32 = 0x1000;
const IR: u32 = RTSOFF + 0x20;
/// Ports racine : 1 à 4 en USB 2, 5 à 8 en USB 3.
pub const PORTS: u8 = 8;

// --- Appareils -------------------------------------------------------------------

pub enum Rep {
    Octets(Vec<u8>),
    Erreur(u8),
}
#[derive(Clone, Default)]
pub struct PortHub {
    pub etat: u16,
    pub change: u16,
    pub app: Option<Box<App>>,
}
#[derive(Clone)]
pub enum Genre {
    Clavier { frappes: VecDeque<[u8; 8]> },
    Hub { ports: Vec<PortHub>, autonome: bool },
    Support(Box<Support>),
    Cle(Box<Cle>),
    Brut,
}
#[derive(Clone)]
pub struct Support {
    pub disque: Disque,
    uas: bool,
    a_rendre: VecDeque<Result<Vec<u8>, u8>>,
    etats: VecDeque<Vec<u8>>,
    a_recevoir: Option<(u32, usize, usize)>,
}
#[derive(Clone, Default)]
pub struct Cle {
    demande: Vec<u8>,
    attendus: usize,
    rapports: VecDeque<Vec<u8>>,
    paquets: VecDeque<Vec<u8>>,
}
#[derive(Clone)]
pub struct App {
    pub vitesse: u8,
    device: [u8; 18],
    config: Vec<u8>,
    rapport: Vec<u8>,
    pub genre: Genre,
    pub menteur: bool,
    /// Réponses honnêtes promises avant le prochain choix.
    sages: u32,
    /// Slot qui lui a donné son adresse ; 0 pour un appareil qui vient d'être branché.
    slot: u8,
}

const RAPPORT_FIDO: [u8; 34] = [
    0x06, 0xd0, 0xf1, 0x09, 0x01, 0xa1, 0x01, 0x09, 0x20, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x40, 0x81, 0x02, 0x09, 0x21, 0x15, 0x00,
    0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x40, 0x91, 0x02, 0xc0,
];

impl App {
    /// Appareil choisi par l'entrée. `ss` : port USB 3.
    pub fn choisir(e: &mut Entree, ss: bool, fond: u8) -> Self {
        let c = e.octet();
        let v = if ss { 4 } else { 3 };
        let mut a = match c % 14 {
            0 | 1 if !ss => Self::clavier(if c % 14 == 1 { 2 } else { 1 }),
            2 | 3 | 13 if fond < 6 => Self::hub(e, if ss { 4 } else if c % 14 == 3 { 1 } else { 3 }, c % 14 != 13, fond),
            7 | 8 => Self::support(v, true, Disque::default()),
            9 if !ss => Self::yubikey(),
            10 => Self::support(v, false, Disque { sans_vidage: true, ..Default::default() }),
            11 => Self::support(v, c & 16 != 0, Disque { etranger: true, ..Default::default() }),
            12 => {
                let mut a = Self::support(v, false, Disque::default());
                (a.genre, a.menteur) = (Genre::Brut, true);
                let n = 9 + e.octet() as usize;
                a.config = vec![9, 2, n as u8, (n >> 8) as u8, 1, 1, 0, 0x80, 50];
                a.config.extend((9..n).map(|_| e.octet()));
                a.device[4] = e.octet();
                a
            }
            _ => Self::support(v, false, Disque::default()),
        };
        a.sages = 0;
        a
    }
    fn neuf(vitesse: u8, mps0: u8, config: Vec<u8>, genre: Genre) -> Self {
        let mut config = config;
        let n = config.len() as u16;
        config[2..4].copy_from_slice(&n.to_le_bytes());
        let device = [18, 1, 0, if vitesse == 4 { 3 } else { 2 }, 0, 0, 0, mps0, 0x27, 6, 1, 0, 0, 0, 1, 2, 3, 1];
        Self { vitesse, device, config, rapport: vec![], genre, menteur: false, sages: 0, slot: 0 }
    }
    pub fn clavier(vitesse: u8) -> Self {
        let mut c = vec![9, 2, 0, 0, 1, 1, 0, 0xa0, 50];
        c.extend([9, 4, 0, 0, 1, 3, 1, 1, 0, 9, 0x21, 0x11, 1, 0, 1, 0x22, 63, 0, 7, 5, 0x81, 3, 8, 0, 10]);
        Self::neuf(vitesse, 8, c, Genre::Clavier { frappes: VecDeque::new() })
    }
    fn hub(e: &mut Entree, vitesse: u8, autonome: bool, fond: u8) -> Self {
        let mut c = vec![9, 2, 0, 0, 1, 1, 0, 0xe0, 0, 9, 4, 0, 0, 1, 9, 0, 0, 0, 7, 5, 0x81, 3, 2, 0, 12];
        if vitesse == 4 {
            c.extend([6, 0x30, 0, 0, 2, 0]);
        }
        let n = e.octet();
        let ports = (0..1 + if n < 224 { n % 4 } else { n % 16 }).map(|_| {
            let mut p = PortHub::default();
            if e.octet() & 1 != 0 {
                p.poser(Some(Self::choisir(e, vitesse == 4, fond + 1)), vitesse == 4);
            }
            p
        }).collect();
        let mut a = Self::neuf(vitesse, if vitesse == 4 { 9 } else { 64 }, c, Genre::Hub { ports, autonome });
        a.device[4] = 9;
        a
    }
    pub fn support(vitesse: u8, uas: bool, disque: Disque) -> Self {
        let ss = vitesse == 4;
        let mps = if ss { 1024u16 } else { 512 }.to_le_bytes();
        let mut c = vec![9, 2, 0, 0, 1, 1, 0, 0xc0, 50, 9, 4, 0, 0, 2, 8, 6, 0x50, 0];
        for a in [0x81, 0x02] {
            c.extend([7, 5, a, 2, mps[0], mps[1], 0]);
            if ss {
                c.extend([6, 0x30, 0, 0, 0, 0]);
            }
        }
        if uas {
            c.extend([9, 4, 0, 1, 4, 8, 6, 0x62, 0]);
            for (a, role) in [(0x04, 1), (0x83, 2), (0x81, 3), (0x02, 4)] {
                c.extend([7, 5, a, 2, mps[0], mps[1], 0]);
                if ss {
                    c.extend([6, 0x30, 0, if role == 1 { 0 } else { 5 }, 0, 0]);
                }
                c.extend([4, 0x24, role, 0]);
            }
        }
        Self::neuf(vitesse, if ss { 9 } else { 64 }, c, Genre::Support(Box::new(Support {
            disque, uas, a_rendre: VecDeque::new(), etats: VecDeque::new(), a_recevoir: None,
        })))
    }
    pub fn yubikey() -> Self {
        let mut c = vec![9, 2, 0, 0, 3, 1, 0, 0x80, 15];
        c.extend([9, 4, 0, 0, 1, 3, 1, 1, 0, 9, 0x21, 0x10, 1, 0, 1, 0x22, 71, 0, 7, 5, 0x81, 3, 8, 0, 10]);
        c.extend([9, 4, 1, 0, 2, 3, 0, 0, 0, 9, 0x21, 0x10, 1, 0, 1, 0x22, 34, 0, 7, 5, 0x04, 3, 64, 0, 2, 7, 5, 0x84, 3, 64, 0, 2]);
        c.extend([9, 4, 2, 0, 3, 0x0b, 0, 0, 0, 54, 0x21]);
        c.extend((0..52).map(|i| if i == 40 { 4 } else { 0 }));
        c.extend([7, 5, 0x02, 2, 64, 0, 0, 7, 5, 0x82, 2, 64, 0, 0, 7, 5, 0x83, 3, 8, 0, 32]);
        let mut a = Self::neuf(1, 64, c, Genre::Cle(Box::default()));
        a.rapport = RAPPORT_FIDO.to_vec();
        a
    }

    /// Réponse honnête à une requête de contrôle.
    fn controle(&mut self, p: [u8; 8]) -> Rep {
        let port = p[4] as usize;
        Rep::Octets(match (p[0], p[1], p[3]) {
            (0x80, 6, 1) => self.device.to_vec(),
            (0x80, 6, 2) => self.config.clone(),
            (0x81, 6, 0x22) => self.rapport.clone(),
            (0x80, 0, _) => vec![matches!(self.genre, Genre::Hub { autonome: true, .. }) as u8, 0],
            (0x00, 9, _) | (0x01, 11, _) | (0x21, 0x0a | 0x0b, _) | (0x20, 12, _) => vec![],
            (0x02, 1, _) => vec![],
            _ => {
                let ss = self.vitesse == 4;
                // Un appareil peut s'être dit hub sans en être un.
                let Genre::Hub { ports, .. } = &mut self.genre else { return Rep::Erreur(trb::CC_STALL) };
                match (p[0], p[1]) {
                    (0xa0, 6) if ss => vec![12, 0x2a, ports.len() as u8, 0, 0, 10, 0, 0, 0, 0, 0, 0],
                    (0xa0, 6) => vec![9, 0x29, ports.len() as u8, 0x20, 0, 10, 0, 0, 0xff],
                    (0xa0, 0) => vec![0; 4],
                    (0x20, 1) => vec![],
                    (0xa3, 0) | (0x23, 1 | 3) => {
                        let Some(x) = port.checked_sub(1).and_then(|i| ports.get_mut(i)) else { return Rep::Erreur(trb::CC_STALL) };
                        match (p[1], p[2]) {
                            (0, _) => return Rep::Octets([x.etat.to_le_bytes(), x.change.to_le_bytes()].concat()),
                            (3, 8) => x.etat |= if ss { 0x200 } else { 0x100 },
                            (3, 4) if !ss => if x.app.is_some() {
                                x.etat |= 2;
                                x.change |= 1 << 4;
                            },
                            (1, f @ 16..=20) => x.change &= !(1 << (f - 16)),
                            (1, 25) => x.change &= !(1 << 6),
                            (1, 26) => x.change &= !(1 << 7),
                            (1, 29) => x.change &= !(1 << 5),
                            q => panic!("requête de port inattendue {q:?}"),
                        }
                        vec![]
                    }
                    _ => panic!("requête inattendue {p:?}"),
                }
            }
        })
    }
    /// Données d'un endpoint IN, ou rien tant qu'il n'en a pas.
    pub fn donner(&mut self, adresse: u8) -> Option<Rep> {
        Some(Rep::Octets(match &mut self.genre {
            Genre::Clavier { frappes } => frappes.pop_front()?.to_vec(),
            Genre::Hub { ports, .. } => {
                let m = ports.iter().enumerate().fold(0u64, |m, (i, p)| if p.change != 0 { m | 2 << i } else { m });
                if m == 0 {
                    return None;
                }
                m.to_le_bytes()[..ports.len() / 8 + 1].to_vec()
            }
            Genre::Support(s) if s.uas && adresse == 0x83 => s.etats.pop_front()?,
            Genre::Support(s) => {
                let r = s.a_rendre.pop_front()?;
                if s.uas && s.etats.is_empty() && let Some((tag, usize::MAX, _)) = s.a_recevoir {
                    s.a_recevoir = None;
                    s.etat(tag, None);
                }
                match r {
                    Ok(b) => b,
                    Err(cc) => return Some(Rep::Erreur(cc)),
                }
            }
            Genre::Cle(c) => if adresse == 0x84 { c.rapports.pop_front()? } else if adresse == 0x82 { c.paquets.pop_front()? } else { return None },
            Genre::Brut => return None,
        }))
    }
    /// Avec des flux, les données confiées avant la commande attendent que l'appareil les demande.
    pub fn pret(&self, adresse: u8) -> bool {
        !matches!(&self.genre, Genre::Support(s) if s.uas && self.vitesse == 4 && adresse == 2 && s.a_recevoir.is_none())
    }
    pub fn recevoir(&mut self, adresse: u8, b: &[u8]) {
        let (honnete, ss) = (!self.menteur, self.vitesse == 4);
        match &mut self.genre {
            Genre::Support(s) => s.recevoir(adresse, b, honnete, ss),
            Genre::Cle(_) if !honnete && (adresse == 4 && b.len() != 64 || adresse == 2 && !(b.len() >= 10 && matches!(b[0], 0x62 | 0x63 | 0x6f))) => {}
            Genre::Cle(c) if adresse == 4 => c.rapport(b),
            Genre::Cle(c) if adresse == 2 => c.message(b),
            _ => {}
        }
    }
}
impl PortHub {
    pub fn poser(&mut self, a: Option<App>, ss: bool) {
        self.etat = match &a {
            None => if ss { 0x200 } else { 0x100 },
            Some(_) if ss => 0x203,
            Some(x) => 0x101 | match x.vitesse { 3 => 1 << 10, 2 => 1 << 9, _ => 0 },
        };
        self.change |= 1;
        self.app = a.map(Box::new);
    }
}
impl Support {
    fn etat(&mut self, tag: u32, sense: Option<[u8; 3]>) {
        let mut e = vec![3, 0, (tag >> 8) as u8, tag as u8, 0, 0, if sense.is_some() { 2 } else { 0 }, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        if let Some(s) = sense {
            e[15] = 18;
            e.extend([0x70, 0, s[0], 0, 0, 0, 0, 10, 0, 0, 0, 0, s[1], s[2], 0, 0, 0, 0]);
        }
        self.etats.push_back(e);
    }
    fn csw(&mut self, tag: u32, reste: usize, echec: u8) {
        self.a_rendre.push_back(Ok([&b"USBS"[..], &tag.to_le_bytes(), &(reste as u32).to_le_bytes(), &[echec]].concat()));
    }
    fn recevoir(&mut self, adresse: u8, b: &[u8], honnete: bool, ss: bool) {
        if self.uas && adresse == 4 {
            // Un descripteur menteur a pu faire prendre cet endpoint pour un autre.
            if honnete {
                assert_eq!((b.len(), b[0]), (32, 1), "IU de commande");
            } else if (b.len(), b[0]) != (32, 1) {
                return;
            }
            self.a_rendre.clear();
            self.etats.clear();
            self.a_recevoir = None;
            let tag = u32::from(b[2]) << 8 | u32::from(b[3]);
            let n = if matches!(b[16], 0x28 | 0x2a) { b[24] as usize * S } else { 0 };
            let pret = |g| vec![g, 0, b[2], b[3]];
            return match self.disque.commande(&b[16..26], n) {
                Suite::Rien => self.etat(tag, None),
                Suite::Refus(s) => self.etat(tag, Some(s)),
                Suite::Entree(v) => {
                    self.a_rendre.push_back(Ok(v));
                    if ss {
                        self.etat(tag, None);
                    } else {
                        self.etats.push_back(pret(6));
                        self.a_recevoir = Some((tag, usize::MAX, 0));
                    }
                }
                Suite::Sortie(lba, n) => {
                    if !ss {
                        self.etats.push_back(pret(7));
                    }
                    self.a_recevoir = Some((tag, lba, n));
                }
            };
        }
        if let Some((tag, lba, n)) = self.a_recevoir.take_if(|x| x.1 != usize::MAX) {
            if honnete {
                assert_eq!(b.len(), n, "données d'écriture");
            }
            self.disque.ecrire(lba, b, honnete);
            return if self.uas { self.etat(tag, None) } else { self.csw(tag, n.saturating_sub(b.len()), 0) };
        }
        if self.uas {
            return;
        }
        if honnete {
            assert!(b.len() == 31 && b[..4] == *b"USBC", "CBW attendu");
        } else if b.len() != 31 {
            return;
        }
        self.a_rendre.clear();
        let tag = u32::from_le_bytes(b[4..8].try_into().unwrap());
        let n = u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize;
        match self.disque.commande(&b[15..15 + b[14] as usize], n) {
            Suite::Rien => self.csw(tag, 0, 0),
            Suite::Entree(v) => {
                self.a_rendre.push_back(Ok(v));
                self.csw(tag, 0, 0);
            }
            Suite::Sortie(lba, n) => self.a_recevoir = Some((tag, lba, n)),
            Suite::Refus(s) => {
                self.disque.sense = s;
                if n != 0 {
                    self.a_rendre.push_back(Err(trb::CC_STALL));
                }
                self.csw(tag, n, 1);
            }
        }
    }
}
impl Cle {
    fn rapport(&mut self, b: &[u8]) {
        assert_eq!(b.len(), 64, "rapport FIDO");
        let mut r = vec![0; 64];
        r[..4].copy_from_slice(&b[..4]);
        if b[4] == 0x86 {
            (r[4], r[6]) = (0x86, 17);
            r[7..15].copy_from_slice(&b[7..15]);
            r[15..19].copy_from_slice(&[1, 2, 3, 4]);
            (r[19], r[23]) = (2, 4);
            self.rapports.clear();
            self.rapports.push_back(r);
            return;
        }
        if b[4] == 0x91 {
            (r[4], r[6], r[7]) = (0x90, 1, 0x2d);
            self.rapports.push_back(r);
            return;
        }
        if b[4] == 0x90 {
            self.attendus = u16::from_be_bytes([b[5], b[6]]) as usize;
            self.demande = b[7..].to_vec();
        } else {
            self.demande.extend(&b[5..]);
        }
        if self.demande.len() < self.attendus {
            return;
        }
        // Elle travaille, puis rend le double de ce qu'elle a reçu.
        let mut t = r.clone();
        (t[4], t[6], t[7]) = (0xbb, 1, 1);
        self.rapports.push_back(t);
        self.demande.truncate(self.attendus);
        let mut v = [vec![0], self.demande.clone(), self.demande.clone()].concat();
        v.truncate(4096);
        (r[4], r[5], r[6]) = (0x90, (v.len() >> 8) as u8, v.len() as u8);
        let n = v.len().min(57);
        r[7..7 + n].copy_from_slice(&v[..n]);
        self.rapports.push_back(r);
        for (k, c) in v[n..].chunks(59).enumerate() {
            let mut r = vec![0; 64];
            r[..4].copy_from_slice(&b[..4]);
            r[4] = k as u8;
            r[5..5 + c.len()].copy_from_slice(c);
            self.rapports.push_back(r);
        }
    }
    fn message(&mut self, b: &[u8]) {
        assert!(b.len() >= 10, "message CCID");
        let (genre, corps): (u8, &[u8]) = match b[0] {
            0x62 => (0x80, &[0x3b, 0]),
            0x63 => (0x81, &[]),
            0x6f => (0x80, &[1, 2, 3, 0x90, 0]),
            x => panic!("message CCID {x:02x}"),
        };
        let mut r = vec![genre, corps.len() as u8, 0, 0, 0, 0, b[6], 0, 0, 0];
        r.extend(corps);
        self.paquets.push_back(r);
    }
}

/// Le pilote confie au contrôleur une chose fausse : défaut, sauf si le contrôleur l'a trompé.
macro_rules! fautif {
    ($m:expr, $($x:tt)*) => {
        if $m.mode == Mode::Appareils { panic!($($x)*) } else { crate::monde::sortir(crate::monde::TUE) }
    };
}
macro_rules! exiger {
    ($m:expr, $c:expr, $($x:tt)*) => {
        if !($c) { fautif!($m, $($x)*) }
    };
}

// --- Contrôleur --------------------------------------------------------------------

#[derive(Default, Clone, Copy)]
struct EpFaux {
    deq: u64,
    ccs: bool,
    sonne: bool,
    flux: u64,
}
#[derive(Default, Clone, Copy)]
struct SlotFaux {
    actif: bool,
    port: u8,
    route: u32,
    sortie: u64,
    ep0: EpFaux,
    eps: [Option<EpFaux>; 32],
}
/// Qui ment en plus des appareils.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode {
    Appareils,
    /// Le contrôleur aussi : registres et événements faux.
    Controleur,
    /// Le pilote est pris en main ; le contrôleur ne fait rien de ce qu'il demande.
    Pilote,
}
pub struct Machine {
    pub mode: Mode,
    pub e: Entree,
    config_pci: [u8; 256],
    pages: usize,
    usbcmd: u32,
    usbsts: u32,
    iman: u32,
    config: u32,
    dcbaap: u64,
    crcr: u64,
    cmd: EpFaux,
    erstba: u64,
    ev_idx: usize,
    ev_cycle: bool,
    file: VecDeque<Trb>,
    portsc: [u32; PORTS as usize],
    pub apps: [Option<App>; PORTS as usize],
    slots: [SlotFaux; 33],
    /// Appareils retirés : ce qu'ils ont confirmé doit s'y trouver encore.
    pub partis: Vec<App>,
    /// Une page épuisée laisserait l'USB inutilisable jusqu'au redémarrage.
    pub epuise: bool,
}
static M: Mutex<Option<Machine>> = Mutex::new(None);

struct Arene(*mut u8);
unsafe impl Sync for Arene {}
unsafe impl Send for Arene {}
static ARENE: std::sync::OnceLock<Arene> = std::sync::OnceLock::new();
pub fn arene() -> *mut u8 {
    ARENE.get_or_init(|| Arene(unsafe { std::alloc::alloc_zeroed(std::alloc::Layout::from_size_align(PAGES * 4096, 65536).unwrap()) })).0
}

pub fn machine() -> impl std::ops::DerefMut<Target = Machine> {
    struct G(MutexGuard<'static, Option<Machine>>);
    impl std::ops::Deref for G {
        type Target = Machine;
        fn deref(&self) -> &Machine {
            self.0.as_ref().expect("machine")
        }
    }
    impl std::ops::DerefMut for G {
        fn deref_mut(&mut self) -> &mut Machine {
            self.0.as_mut().expect("machine")
        }
    }
    G(match M.try_lock() {
        Ok(g) => g,
        Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        Err(_) => panic!("machine reprise"),
    })
}
pub fn installer(e: Entree, mode: Mode) {
    let mut c = [0u8; 256];
    c[..4].copy_from_slice(&[0x86, 0x80, 0x01, 0xa0]);
    (c[6], c[9], c[10], c[11]) = (0x10, 0x30, 3, 0x0c);
    c[0x10..0x14].copy_from_slice(&0xf000_0000u32.to_le_bytes());
    c[0x34] = 0x50;
    c[0x50] = 5;
    let m = Machine {
        mode, e, config_pci: c, pages: 0, usbcmd: 0, usbsts: 1, iman: 0, config: 0, dcbaap: 0, crcr: 0, cmd: EpFaux::default(), erstba: 0,
        ev_idx: 0, ev_cycle: true, file: VecDeque::new(), portsc: [0x2a0; 8], apps: Default::default(), slots: [SlotFaux::default(); 33], partis: vec![], epuise: false,
    };
    *M.lock().unwrap_or_else(|p| p.into_inner()) = Some(m);
}
pub fn retirer() {
    *M.lock().unwrap_or_else(|p| p.into_inner()) = None;
}
pub fn pci(o: usize, n: usize, v: Option<u32>) -> u32 {
    let mut m = machine();
    if let Some(v) = v {
        m.config_pci[o..o + n].copy_from_slice(&v.to_le_bytes()[..n]);
        return 0;
    }
    let mut b = [0; 4];
    b[..n].copy_from_slice(&m.config_pci[o..o + n]);
    u32::from_le_bytes(b)
}
pub fn page_neuve() -> u64 {
    let mut m = machine();
    let n = m.pages;
    assert!(n < PAGES);
    unsafe { core::ptr::write_bytes(arene().add(n * 4096), 0, 4096) };
    m.pages += 1;
    m.epuise |= m.pages == PAGES;
    0x10_0000 + 4096 * n as u64
}
pub fn registre_lire(o: u32) -> u32 {
    let mut m = machine();
    let v = m.lire(o);
    if m.mode == Mode::Controleur && o >= CAPLEN && m.e.octet() > 250 {
        let k = m.e.octet();
        return if k > 250 { u32::MAX } else { v ^ (m.e.octet() as u32) << (k & 3) * 8 };
    }
    v
}
pub fn registre_ecrire(o: u32, v: u32) {
    machine().ecrire(o, v)
}

impl Machine {
    /// Vue de l'adresse, qui doit tenir dans les pages accordées.
    fn p(&self, a: u64, n: usize) -> *mut u8 {
        let o = a.checked_sub(IOVA0).unwrap_or_else(|| fautif!(self, "adresse DMA sous les pages accordées")) as usize;
        exiger!(self, o + n <= self.pages * 4096, "DMA hors des pages accordées : {a:#x}");
        unsafe { arene().add(o) }
    }
    fn l32(&self, a: u64) -> u32 {
        unsafe { self.p(a, 4).cast::<u32>().read_volatile() }
    }
    fn e32(&self, a: u64, v: u32) {
        unsafe { self.p(a, 4).cast::<u32>().write_volatile(v) }
    }
    fn l64(&self, a: u64) -> u64 {
        self.l32(a) as u64 | (self.l32(a + 4) as u64) << 32
    }
    fn octets(&self, a: u64, n: usize) -> Vec<u8> {
        unsafe { core::slice::from_raw_parts(self.p(a, n), n).to_vec() }
    }
    fn copier(&self, a: u64, b: &[u8]) {
        unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), self.p(a, b.len()), b.len()) }
    }
    fn trb(&self, a: u64) -> Trb {
        Trb { d: [self.l32(a), self.l32(a + 4), self.l32(a + 8), self.l32(a + 12)] }
    }

    fn evenement(&mut self, t: Trb) {
        if self.erstba == 0 || self.usbcmd & 1 == 0 {
            self.file.push_back(t);
            return;
        }
        let mut t = t;
        if self.mode == Mode::Controleur {
            let c = self.e.octet();
            if c > 220 {
                let k = self.e.octet();
                t.d[k as usize >> 3 & 3] ^= (self.e.octet() as u32) << (k & 3) * 8;
                if c > 250 {
                    let t = t;
                    self.ecrire_evenement(t);
                }
            } else if c == 220 {
                return;
            }
        }
        self.ecrire_evenement(t);
    }
    fn ecrire_evenement(&mut self, t: Trb) {
        let (base, n) = (self.l64(self.erstba), self.l32(self.erstba + 8) as usize);
        let a = base + 16 * self.ev_idx as u64;
        // Sans place, un vrai contrôleur attend ; ici l'anneau est plus grand que tout ce qui
        // peut être en vol, sauf défaut.
        for k in 0..3 {
            self.e32(a + 4 * k, t.d[k as usize]);
        }
        self.e32(a + 12, t.d[3] & !1 | self.ev_cycle as u32);
        self.ev_idx += 1;
        if self.ev_idx == n {
            (self.ev_idx, self.ev_cycle) = (0, !self.ev_cycle);
        }
        self.usbsts |= 1 << 3;
        if self.usbcmd & 4 != 0 && self.iman & 2 != 0 {
            crate::hardware::usb::signaler();
        }
    }
    fn ev_port(&mut self, port: u8) {
        self.evenement(Trb { d: [(port as u32) << 24, 0, 1 << 24, trb::EV_PORT << 10] });
    }
    fn ev_transfert(&mut self, a: u64, cc: u8, residu: usize, slot: u8, dci: u8) {
        self.evenement(Trb::neuf(a, (cc as u32) << 24 | residu as u32, trb::EV_TRANSFERT, (slot as u32) << 24 | (dci as u32) << 16));
    }

    pub fn brancher(&mut self, port: u8, a: App) {
        let i = port as usize - 1;
        self.portsc[i] = 0x200 | 1 | 1 << 17 | (a.vitesse as u32) << 10 | if port > 4 { 2 } else { 0 };
        self.apps[i] = Some(a);
        self.ev_port(port);
    }
    pub fn debrancher(&mut self, port: u8) {
        let i = port as usize - 1;
        self.portsc[i] = 0x2a0 | 1 << 17;
        self.partis.extend(self.apps[i].take());
        self.ev_port(port);
        self.servir();
    }
    pub fn app(&mut self, port: u8, route: u32) -> Option<&mut App> {
        Self::viser(&mut self.apps, port, route)
    }
    /// L'appareil auquel ce slot a donné une adresse. Son remplaçant sur le même port n'en a pas
    /// encore : il ne répond pas aux échanges destinés à l'ancien.
    fn adresse(&mut self, s: u8) -> Option<&mut App> {
        let sl = self.slots[s as usize];
        self.app(sl.port, sl.route).filter(|a| a.slot == s)
    }
    fn viser(apps: &mut [Option<App>; PORTS as usize], port: u8, route: u32) -> Option<&mut App> {
        let mut d = apps.get_mut((port as usize).checked_sub(1)?)?.as_mut()?;
        let mut r = route;
        while r != 0 {
            let Genre::Hub { ports, .. } = &mut d.genre else { return None };
            d = ports.get_mut(((r & 0xf) as usize).checked_sub(1)?)?.app.as_deref_mut()?;
            r >>= 4;
        }
        Some(d)
    }
    /// Applique `f` à chaque appareil présent.
    pub fn chacun(&mut self, partis: bool, f: &mut dyn FnMut(&mut App)) {
        fn descendre(a: &mut App, f: &mut dyn FnMut(&mut App)) {
            f(a);
            if let Genre::Hub { ports, .. } = &mut a.genre {
                ports.iter_mut().filter_map(|p| p.app.as_deref_mut()).for_each(|a| descendre(a, f));
            }
        }
        self.apps.iter_mut().flatten().chain(self.partis.iter_mut().filter(|_| partis)).for_each(|a| descendre(a, f));
    }

    /// Fait mentir l'appareil si l'entrée le veut. `None` : il se tait.
    fn mentir(&mut self, port: u8, route: u32, r: Rep) -> Option<Rep> {
        let Self { e, apps, .. } = self;
        let Some(a) = Self::viser(apps, port, route) else { return Some(Rep::Erreur(trb::CC_TRANSACTION)) };
        if a.sages > 0 {
            a.sages -= 1;
            return Some(r);
        }
        let c = e.octet();
        if c < 200 {
            a.sages = (c as u32 * c as u32) / 8;
            return Some(r);
        }
        a.menteur = true;
        let mut v = match r {
            Rep::Octets(v) => v,
            x => return Some(x),
        };
        let place = |e: &mut Entree, n: usize| (e.octet() as usize | if n > 256 { (e.octet() as usize) << 8 } else { 0 }) % n.max(1);
        match c {
            200..=219 if !v.is_empty() => for _ in 0..1 + (c & 3) {
                let o = place(e, v.len());
                v[o] = e.octet();
            },
            220..=227 => {
                let n = place(e, v.len() + 1);
                v.truncate(n);
            }
            228..=235 => {
                let n = e.octet();
                v = (0..n).map(|_| e.octet()).collect();
            }
            236..=239 => (0..1 + (c & 3) * 16).for_each(|_| v.push(e.octet())),
            240..=243 => return Some(Rep::Erreur(trb::CC_STALL)),
            244..=247 => return Some(Rep::Erreur(trb::CC_TRANSACTION)),
            248 | 249 => return Some(Rep::Erreur(3)),
            250 | 251 => return None,
            252..=255 if !v.is_empty() => {
                const M: [u32; 8] = [0, 1, 0x7fff_ffff, 0x8000_0000, u32::MAX, 0xffff_fffe, 0x100, 0xffff];
                let (o, m) = (place(e, v.len()), M[e.octet() as usize % 8]);
                let b = if c & 1 == 0 { m.to_le_bytes() } else { m.to_be_bytes() };
                v.iter_mut().skip(o).zip(b).take(if c & 2 == 0 { 4 } else { 2 }).for_each(|(d, s)| *d = s);
            }
            _ => {}
        }
        Some(Rep::Octets(v))
    }

    fn ctx(&self, slot: u8, dci: u8) -> u64 {
        self.slots[slot as usize].sortie + 32 * dci as u64
    }
    fn etat(&self, slot: u8, dci: u8) -> u32 {
        self.l32(self.ctx(slot, dci)) & 7
    }
    fn poser_etat(&self, slot: u8, dci: u8, e: u32) {
        let a = self.ctx(slot, dci);
        self.e32(a, self.l32(a) & !7 | e);
    }

    /// Le temps passe : les endpoints en attente sont servis à nouveau.
    pub fn servir(&mut self) {
        for s in 1..=32u8 {
            if !self.slots[s as usize].actif {
                continue;
            }
            for dci in 2..32u8 {
                if self.slots[s as usize].eps[dci as usize].is_some_and(|e| e.sonne) {
                    self.ep(s, dci);
                }
            }
        }
    }
    fn ep(&mut self, s: u8, dci: u8) {
        for _ in 0..64 {
            let sl = self.slots[s as usize];
            let mut e = sl.eps[dci as usize].unwrap_or_else(|| fautif!(self, "sonnette sur un endpoint fermé"));
            if self.etat(s, dci) != 1 {
                return;
            }
            let t = self.trb(e.deq);
            if t.cycle() != e.ccs {
                e.sonne = false;
                self.slots[s as usize].eps[dci as usize] = Some(e);
                return;
            }
            if t.type_() == trb::LINK {
                (e.deq, e.ccs) = (t.ptr(), e.ccs ^ (t.d[3] & trb::TC != 0));
                self.slots[s as usize].eps[dci as usize] = Some(e);
                continue;
            }
            exiger!(self, t.type_() == trb::NORMAL, "TRB d'un endpoint");
            let l = (t.d[2] & 0x1ffff) as usize;
            self.p(t.ptr(), l);
            let adresse = dci >> 1 | (dci & 1) << 7;
            let r = match self.adresse(s) {
                None => Rep::Erreur(trb::CC_TRANSACTION),
                Some(a) if dci & 1 == 1 => match a.donner(adresse) {
                    Some(r) => match self.mentir(sl.port, sl.route, r) {
                        Some(r) => r,
                        None => return,
                    },
                    None => return,
                },
                Some(a) if !a.pret(adresse) => return,
                Some(_) => {
                    let b = self.octets(t.ptr(), l);
                    match self.mentir(sl.port, sl.route, Rep::Octets(vec![])) {
                        None => return,
                        Some(Rep::Erreur(c)) => Rep::Erreur(c),
                        Some(_) => {
                            self.adresse(s).unwrap().recevoir(adresse, &b);
                            Rep::Octets(b)
                        }
                    }
                }
            };
            let (cc, passes) = match r {
                Rep::Erreur(c) => (c, 0),
                Rep::Octets(b) if dci & 1 == 1 => {
                    let n = b.len().min(l);
                    self.copier(t.ptr(), &b[..n]);
                    (if b.len() > l { 3 } else if n < l { trb::CC_PAQUET_COURT } else { trb::CC_SUCCES }, n)
                }
                Rep::Octets(b) => (trb::CC_SUCCES, b.len()),
            };
            let ici = e.deq;
            if !matches!(cc, trb::CC_SUCCES | trb::CC_PAQUET_COURT) {
                self.poser_etat(s, dci, 2);
            } else {
                e.deq += 16;
            }
            self.slots[s as usize].eps[dci as usize] = Some(e);
            self.ev_transfert(ici, cc, l - passes, s, dci);
        }
    }

    fn ep0(&mut self, s: u8) {
        let mut setup = None;
        let mut donnees: Option<(u64, u64, usize)> = None;
        for _ in 0..64 {
            let sl = self.slots[s as usize];
            if !sl.actif || self.etat(s, 1) != 1 {
                return;
            }
            let ici = sl.ep0.deq;
            let t = self.trb(ici);
            if t.cycle() != sl.ep0.ccs {
                return;
            }
            let e = &mut self.slots[s as usize].ep0;
            if t.type_() == trb::LINK {
                (e.deq, e.ccs) = (t.ptr(), e.ccs ^ (t.d[3] & trb::TC != 0));
                continue;
            }
            e.deq += 16;
            match t.type_() {
                trb::SETUP => {
                    exiger!(self, t.d[3] & trb::IDT != 0 && t.d[2] & 0x1ffff == 8, "Setup mal formé");
                    let mut p = [0u8; 8];
                    p[..4].copy_from_slice(&t.d[0].to_le_bytes());
                    p[4..].copy_from_slice(&t.d[1].to_le_bytes());
                    setup = Some((ici, p));
                }
                trb::DATA => donnees = Some((ici, t.ptr(), (t.d[2] & 0x1ffff) as usize)),
                trb::STATUS => {
                    let (debut, p) = setup.take().unwrap_or_else(|| fautif!(self, "Status sans Setup"));
                    let d = donnees.take();
                    let r = match self.adresse(s) {
                        None => Some(Rep::Erreur(trb::CC_TRANSACTION)),
                        Some(a) => {
                            let r = a.controle(p);
                            self.mentir(sl.port, sl.route, r)
                        }
                    };
                    match r {
                        None => {
                            // Muet : la lecture reste sur cette demande, sans fin.
                            self.slots[s as usize].ep0.deq = debut;
                            return;
                        }
                        Some(Rep::Erreur(cc)) => {
                            self.poser_etat(s, 1, 2);
                            self.ev_transfert(d.map_or(ici, |d| d.0), cc, 0, s, 1);
                            return;
                        }
                        Some(Rep::Octets(b)) => {
                            if let Some((a, tampon, l)) = d {
                                if b.len() > l && self.adresse(s).is_some_and(|a| a.menteur) && self.e.octet() & 1 != 0 {
                                    self.poser_etat(s, 1, 2);
                                    self.ev_transfert(a, 3, 0, s, 1);
                                    return;
                                }
                                let n = b.len().min(l);
                                self.copier(tampon, &b[..n]);
                                if n < l {
                                    self.ev_transfert(a, trb::CC_PAQUET_COURT, l - n, s, 1);
                                }
                            }
                            self.ev_transfert(ici, trb::CC_SUCCES, 0, s, 1);
                        }
                    }
                }
                x => fautif!(self, "TRB {x} sur l'EP0"),
            }
        }
    }

    fn commandes(&mut self) {
        for _ in 0..512 {
            let ici = self.cmd.deq;
            let t = self.trb(ici);
            if t.cycle() != self.cmd.ccs {
                return;
            }
            if t.type_() == trb::LINK {
                (self.cmd.deq, self.cmd.ccs) = (t.ptr(), self.cmd.ccs ^ (t.d[3] & trb::TC != 0));
                continue;
            }
            self.cmd.deq += 16;
            let (cc, slot) = self.commande(t);
            self.evenement(Trb::neuf(ici, (cc as u32) << 24, trb::EV_COMMANDE, (slot as u32) << 24));
        }
        fautif!(self, "anneau de commandes sans fin");
    }
    fn commande(&mut self, t: Trb) -> (u8, u8) {
        let s = t.slot();
        if t.type_() == trb::ENABLE_SLOT {
            let max = self.config as usize;
            let Some(s) = (1..=max).find(|&i| !self.slots[i].actif) else { return (9, 0) };
            self.slots[s] = SlotFaux { actif: true, ..Default::default() };
            return (1, s as u8);
        }
        exiger!(self, s != 0 && (s as usize) < 33 && self.slots[s as usize].actif, "commande sur un slot fermé");
        let (e, i) = (t.ptr(), s as usize);
        let cc = match t.type_() {
            trb::DISABLE_SLOT => {
                self.slots[i] = SlotFaux::default();
                1
            }
            trb::ADDRESS_DEVICE => {
                let (s0, s1, ep1) = (self.l32(e + 32), self.l32(e + 36), self.l32(e + 68));
                let deq = self.l64(e + 72);
                exiger!(self, self.l32(e + 4) == 3 && s0 >> 27 == 1 && ep1 >> 3 & 7 == 4 && deq & 1 == 1, "contexte d'adressage");
                let (port, route) = ((s1 >> 16) as u8, s0 & 0xf_ffff);
                let sortie = self.l64(self.dcbaap + 8 * s as u64);
                let sl = &mut self.slots[i];
                (sl.port, sl.route, sl.sortie) = (port, route, sortie);
                sl.ep0 = EpFaux { deq: deq & !0xf, ccs: true, ..Default::default() };
                match self.app(port, route) {
                    None => trb::CC_TRANSACTION,
                    Some(_) => match self.mentir(port, route, Rep::Octets(vec![])) {
                        Some(Rep::Octets(_)) => {
                            for k in (0..64).step_by(4) {
                                self.e32(sortie + k, self.l32(e + 32 + k));
                            }
                            self.e32(sortie + 12, 2 << 27 | s as u32);
                            self.poser_etat(s, 1, 1);
                            self.app(port, route).unwrap().slot = s;
                            1
                        }
                        _ => trb::CC_TRANSACTION,
                    },
                }
            }
            trb::EVALUATE_CONTEXT => {
                exiger!(self, self.l32(e + 4) == 2, "Evaluate Context");
                let a = self.ctx(s, 1) + 4;
                self.e32(a, self.l32(a) & 0xffff | self.l32(e + 68) & 0xffff_0000);
                1
            }
            trb::CONFIGURE_ENDPOINT => {
                let (drop, add, s0) = (self.l32(e), self.l32(e + 4), self.l32(e + 32));
                exiger!(self, drop == 0 && add & 3 == 1, "Configure Endpoint");
                let sortie = self.slots[i].sortie;
                for dci in 2..32u64 {
                    if add & 1 << dci == 0 {
                        continue;
                    }
                    exiger!(self, s0 >> 27 >= dci as u32, "Context Entries trop petit");
                    let c = e + (dci + 1) * 32;
                    let (d0, d1, deq) = (self.l32(c), self.l32(c + 4), self.l64(c + 8));
                    exiger!(self, d1 >> 16 != 0 && d1 >> 3 & 3 != 0 && d1 >> 5 & 1 == dci as u32 & 1, "contexte d'endpoint");
                    let mut ep = EpFaux::default();
                    if d0 >> 10 & 0x1f != 0 {
                        ep.flux = deq & !0xf;
                        let x = self.l64(ep.flux + 16);
                        exiger!(self, x >> 1 & 7 == 1, "contexte de flux");
                        (ep.deq, ep.ccs) = (x & !0xf, x & 1 != 0);
                    } else {
                        (ep.deq, ep.ccs) = (deq & !0xf, deq & 1 != 0);
                    }
                    self.slots[i].eps[dci as usize] = Some(ep);
                    for k in (0..32).step_by(4) {
                        self.e32(sortie + dci * 32 + k, self.l32(c + k));
                    }
                    self.poser_etat(s, dci as u8, 1);
                }
                for k in [0, 4, 8] {
                    self.e32(sortie + k, self.l32(e + 32 + k));
                }
                self.e32(sortie + 12, self.l32(sortie + 12) & 0x07ff_ffff | 3 << 27);
                1
            }
            c @ (trb::RESET_ENDPOINT | trb::STOP_ENDPOINT | trb::SET_TR_DEQUEUE) => {
                let dci = t.endpoint();
                exiger!(self, dci == 1 || self.slots[i].eps[dci as usize].is_some(), "commande sur un endpoint fermé");
                let etat = self.etat(s, dci);
                let bon = match c {
                    trb::RESET_ENDPOINT => etat == 2,
                    trb::STOP_ENDPOINT => etat == 1,
                    _ => etat == 3,
                };
                if !bon {
                    return (trb::CC_ETAT_CONTEXTE, s);
                }
                let ep = if dci == 1 { self.slots[i].ep0 } else { self.slots[i].eps[dci as usize].unwrap() };
                match c {
                    trb::SET_TR_DEQUEUE => {
                        // Un anneau arrêté ne repart qu'à la sonnette.
                        self.poser_etat(s, dci, 1);
                        let n = EpFaux { deq: t.ptr() & !0xf, ccs: t.ptr() & 1 != 0, sonne: false, flux: ep.flux };
                        if dci == 1 { self.slots[i].ep0 = n } else { self.slots[i].eps[dci as usize] = Some(n) }
                    }
                    trb::STOP_ENDPOINT => {
                        self.poser_etat(s, dci, 3);
                        let x = self.trb(ep.deq);
                        if x.cycle() == ep.ccs && x.type_() != trb::LINK {
                            let l = (x.d[2] & 0x1ffff) as usize;
                            self.ev_transfert(ep.deq, trb::CC_ARRETE, l, s, dci);
                        }
                    }
                    _ => self.poser_etat(s, dci, 3),
                }
                1
            }
            x => fautif!(self, "commande inattendue {x}"),
        };
        (cc, s)
    }

    fn lire(&mut self, o: u32) -> u32 {
        const OP: u32 = CAPLEN;
        match o {
            0x00 => CAPLEN | 0x0110 << 16,
            0x04 => 32 | 1 << 8 | (PORTS as u32) << 24,
            0x08 => 1 << 27 | 1 << 4,
            0x10 => 1 | 1 << 12 | (XECP / 4) << 16,
            0x14 => DBOFF,
            0x18 => RTSOFF,
            XECP => 1 | 4 << 8,
            0x1010 => 2 | 8 << 8 | 0x0200 << 16,
            0x1014 | 0x1034 => 0x2042_5355,
            0x1018 => 1 | 4 << 8,
            0x1030 => 2 | 0x0300 << 16,
            0x1038 => 5 | 4 << 8,
            OP => self.usbcmd,
            0x44 => self.usbsts,
            0x48 => 1,
            0x78 => self.config,
            0x440..0x4c0 if o % 16 == 0 => self.portsc[(o as usize - 0x440) / 16],
            IR => self.iman,
            _ => 0,
        }
    }
    fn ecrire(&mut self, o: u32, v: u32) {
        let bas = |x: u64| x & !0xffff_ffff | v as u64;
        let haut = |x: u64| x & 0xffff_ffff | (v as u64) << 32;
        match o {
            0x40 if v & 2 != 0 => {
                (self.usbcmd, self.usbsts, self.config, self.iman, self.erstba) = (0, 1, 0, 0, 0);
                (self.ev_idx, self.ev_cycle) = (0, true);
                self.slots = [SlotFaux::default(); 33];
            }
            0x40 => {
                self.usbcmd = v;
                if v & 1 != 0 {
                    self.usbsts &= !1;
                    while let Some(t) = self.file.pop_front() {
                        self.evenement(t);
                    }
                } else {
                    self.usbsts |= 1;
                }
            }
            0x44 => self.usbsts &= !(v & 0x18),
            0x58 => self.crcr = bas(self.crcr),
            0x5c => {
                self.crcr = haut(self.crcr);
                self.cmd = EpFaux { deq: self.crcr & !0x3f, ccs: self.crcr & 1 != 0, ..Default::default() };
            }
            0x70 => self.dcbaap = bas(self.dcbaap),
            0x74 => self.dcbaap = haut(self.dcbaap),
            0x78 => self.config = v,
            0x440..0x4c0 if o % 16 == 0 => {
                let i = (o as usize - 0x440) / 16;
                exiger!(self, v & 2 == 0, "port désactivé par le pilote");
                self.portsc[i] &= !(v & 0x00fe_0000);
                if v & 1 << 4 != 0 {
                    exiger!(self, i < 4, "reset USB 2 d'un port USB 3");
                    if self.portsc[i] & 1 != 0 {
                        self.portsc[i] |= 2 | 1 << 21;
                        self.ev_port(i as u8 + 1);
                    }
                }
            }
            IR => self.iman = v & 2,
            0x3030 => self.erstba = bas(self.erstba),
            0x3034 => self.erstba = haut(self.erstba),
            _ if self.mode == Mode::Pilote && (DBOFF..DBOFF + 0x400).contains(&o) => {}
            DBOFF => self.commandes(),
            x if x > DBOFF && x <= DBOFF + 128 => {
                let s = ((x - DBOFF) / 4) as u8;
                exiger!(self, self.slots[s as usize].actif, "sonnette d'un slot fermé");
                let dci = v as u8;
                if dci == 1 {
                    return self.ep0(s);
                }
                let e = self.slots[s as usize].eps[dci as usize].as_mut().unwrap_or_else(|| fautif!(self, "sonnette d'un endpoint fermé"));
                exiger!(self, (v >> 16 != 0) == (e.flux != 0), "numéro de flux");
                e.sonne = true;
                self.ep(s, dci);
                self.servir();
            }
            _ => {}
        }
    }
}
