// SPDX-License-Identifier: MIT
//! Le temps, l'utilisateur, le superviseur et les services du noyau autour du pilote.
//!
//! Tout est virtuel et rejouable : la même entrée donne la même suite. Un service bloquant du
//! noyau (écrire les comptes, lire un fichier) tourne sur un second fil qui n'avance que
//! lorsque le premier lui cède la main.
use crate::hardware::usb::{self, Message, fil};
use crate::materiel::{Mode, App, Genre, PORTS, PortHub, machine};
use crate::disque;
use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};

/// Un octet sur deux de l'entrée : appareils d'un côté, utilisateur de l'autre.
#[derive(Clone, Default)]
pub struct Entree {
    d: Vec<u8>,
    i: usize,
}
impl Entree {
    pub fn neuve(d: &[u8], reste: usize) -> Self {
        Self { d: d.iter().skip(reste).step_by(2).copied().collect(), i: 0 }
    }
    /// Zéro une fois l'entrée épuisée : tout redevient honnête.
    pub fn octet(&mut self) -> u8 {
        self.i += 1;
        self.d.get(self.i - 1).copied().unwrap_or(0)
    }
    pub fn vide(&self) -> bool {
        self.i >= self.d.len()
    }
}

static BAVARD: AtomicBool = AtomicBool::new(false);
static US: AtomicU64 = AtomicU64::new(0);
pub fn bavard() -> bool {
    BAVARD.load(Relaxed)
}
pub fn parler(oui: bool) {
    BAVARD.store(oui, Relaxed);
}
pub fn us() -> u64 {
    US.load(Relaxed)
}
pub fn avancer(n: u64) {
    US.fetch_add(n, Relaxed);
}

/// Le pilote quitte : son code remonte jusqu'à [`jouer`].
struct Fin(u64);
/// Arrêté par le superviseur.
pub const TUE: u64 = 125;
pub fn sortir(code: u64) -> ! {
    resume_unwind(Box::new(Fin(code)))
}

// --- Fil des services ---------------------------------------------------------------

#[derive(PartialEq)]
enum Tour {
    Pilote,
    Service,
    Fini,
    Tombe,
}
struct Relais {
    tour: Mutex<Tour>,
    signal: Condvar,
}
impl Relais {
    fn attendre(&self, f: impl Fn(&Tour) -> bool) {
        let g = self.tour.lock().unwrap();
        drop(self.signal.wait_while(g, |t| !f(t)).unwrap());
    }
    fn passer(&self, t: Tour) {
        *self.tour.lock().unwrap() = t;
        self.signal.notify_all();
    }
}
thread_local! {
    /// Relais du service qui tourne sur ce fil.
    static ICI: std::cell::RefCell<Option<Arc<Relais>>> = const { std::cell::RefCell::new(None) };
    static REVEIL: Cell<u64> = const { Cell::new(0) };
}
struct Travail {
    relais: Arc<Relais>,
    fil: std::thread::JoinHandle<()>,
}
static REVEIL_SERVICE: AtomicU64 = AtomicU64::new(0);

// --- État d'un essai -----------------------------------------------------------------

const CLE: u64 = 0x5eed_1234_5678_9abd;
const PID: u64 = 42;

/// Mesures d'un essai, pour juger ce que le banc atteint.
#[derive(Default, Debug, Clone)]
pub struct Bilan {
    pub claviers_admis: u32,
    pub frappes: u32,
    pub ouvertures: u64,
    pub comptes_ecrits: u32,
    pub fichiers_lus: u32,
    pub fichiers_ecrits: u32,
    pub journaux: u32,
    pub echanges: u32,
    pub reconnus: u32,
    pub hubs: u32,
    pub appels: u64,
    pub duree_ms: u64,
    /// Plus long moment sans regarder les ordres : les claviers y sont figés.
    pub gel_ms: u64,
}
/// Temps laissé à un hub pour annoncer un retrait.
const RETRAIT_US: u64 = 500_000;
struct Monde {
    u: Entree,
    alea: u64,
    tic: u64,
    vus: u64,
    prochaine: u64,
    /// Le pilote tourne, et n'est pas dans une prise ou une fermeture du contrôleur.
    sert: bool,
    dans_tic: bool,
    interne: bool,
    accord: bool,
    verrou: bool,
    bloque: bool,
    fini_a: Option<u64>,
    dernier_ordre: u64,
    /// Dernier retrait d'un appareil, et pas entiers du pilote depuis qu'il a dû l'apprendre.
    retrait: u64,
    ordres: u64,
    travail: Option<Travail>,
    mode: Mode,
    bilan: Bilan,
}
struct Cellule(std::cell::UnsafeCell<Option<Monde>>);
// Sûreté : le relais ne laisse tourner qu'un fil à la fois.
unsafe impl Sync for Cellule {}
static W: Cellule = Cellule(std::cell::UnsafeCell::new(None));
fn w() -> &'static mut Monde {
    unsafe { (*W.0.get()).as_mut().expect("monde") }
}

pub fn alea() -> u64 {
    let m = w();
    m.alea = m.alea.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = m.alea;
    z = (z ^ z >> 30).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ z >> 27).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ z >> 31
}
pub fn config(mot: usize) -> u64 {
    if mot == fil::C_MAGIE { fil::MAGIE } else { CLE }
}

pub fn dormir(n: u64) {
    let relais = ICI.with(|r| r.borrow().clone());
    if let Some(r) = relais {
        REVEIL_SERVICE.store(us() / 4000 + n.max(1), Relaxed);
        r.passer(Tour::Pilote);
        r.attendre(|t| *t == Tour::Service);
        return;
    }
    for _ in 0..n.max(1) {
        US.store((us() / 4000 + 1) * 4000, Relaxed);
        battre();
    }
}

/// Tout ce qui se passe quand le temps avance, pilote endormi ou entre deux de ses appels.
fn battre() {
    let m = w();
    let t = us() / 4000;
    if t == m.tic || m.dans_tic {
        return;
    }
    (m.tic, m.dans_tic) = (t, true);
    // Pilote au repos : une ronde sur huit suffit, le reste du temps rien ne change.
    let repos = core::mem::replace(&mut m.vus, m.bilan.appels) == m.bilan.appels && t % 8 != 0;
    if !repos {
        machine().servir();
    }
    if m.sert && !repos {
        usb::heure();
        if let Some(motif) = usb::surveiller(0) {
            m.dans_tic = false;
            assert!(m.mode != Mode::Appareils, "le noyau arrête le pilote : {motif}");
            sortir(TUE);
        }
        while let Some((touche, _)) = usb::frappe() {
            m.bilan.frappes += 1;
            assert!(m.accord || !m.interne, "frappe {touche:02x} sans accord");
        }
        if us() >= m.prochaine && m.fini_a.is_none() {
            if m.u.vide() {
                finir(m);
            } else {
                let n = machine().partis.len();
                geste(m);
                if machine().partis.len() != n {
                    (m.retrait, m.ordres) = (us(), 0);
                }
                const D: [u64; 8] = [0, 4, 20, 100, 500, 1100, 2000, 3000];
                m.prochaine = us() + 1000 * D[m.u.octet() as usize % 8];
            }
        }
        if let Some(d) = m.fini_a {
            if m.mode == Mode::Pilote {
                sortir(TUE);
            }
            assert!(us() - d < 120_000_000, "le pilote n'obéit plus depuis deux minutes");
        }
    }
    servir_travail(m);
    m.dans_tic = false;
}
fn finir(m: &mut Monde) {
    if m.travail.is_none() {
        m.fini_a = Some(us());
        usb::ordonner(0, fil::O_BILAN);
        usb::ordonner(0, fil::O_FINIR);
    }
}
fn servir_travail(m: &mut Monde) {
    let Some(t) = &m.travail else { return };
    if us() / 4000 < REVEIL_SERVICE.load(Relaxed) {
        return;
    }
    t.relais.passer(Tour::Service);
    t.relais.attendre(|t| *t != Tour::Service);
    let fini = match *t.relais.tour.lock().unwrap() {
        Tour::Fini => true,
        Tour::Tombe => panic!("un service du noyau est tombé"),
        _ => false,
    };
    if fini {
        m.travail.take().unwrap().fil.join().unwrap();
    }
}
fn employer(m: &mut Monde, f: impl FnOnce() + Send + 'static) {
    if m.travail.is_some() {
        return;
    }
    let relais = Arc::new(Relais { tour: Mutex::new(Tour::Pilote), signal: Condvar::new() });
    let r = relais.clone();
    let fil = std::thread::spawn(move || {
        r.attendre(|t| *t == Tour::Service);
        ICI.with(|i| *i.borrow_mut() = Some(r.clone()));
        let ok = catch_unwind(AssertUnwindSafe(f)).is_ok();
        r.passer(if ok { Tour::Fini } else { Tour::Tombe });
    });
    REVEIL_SERVICE.store(0, Relaxed);
    m.travail = Some(Travail { relais, fil });
}

// --- Gestes ------------------------------------------------------------------------

fn taper(touches: &[u8]) {
    machine().chacun(false, &mut |a| {
        if let Genre::Clavier { frappes } = &mut a.genre {
            for t in touches {
                frappes.push_back([0, 0, *t, 0, 0, 0, 0, 0]);
                frappes.push_back([0; 8]);
            }
        }
    });
}
/// Port de hub visé par l'entrée, s'il existe.
fn port_de_hub(e: &mut Entree, f: &mut dyn FnMut(&mut PortHub, bool)) {
    let (p, prof) = (e.octet(), e.octet());
    let mut m = machine();
    let Some(mut a) = m.apps[(p % PORTS) as usize].as_mut() else { return };
    let mut c = prof;
    loop {
        let ss = a.vitesse == 4;
        let Genre::Hub { ports, .. } = &mut a.genre else { return };
        let n = ports.len();
        let x = &mut ports[c as usize % n];
        let descendre = c & 0x80 != 0 && x.app.as_ref().is_some_and(|a| matches!(a.genre, Genre::Hub { .. }));
        if !descendre {
            return f(x, ss);
        }
        a = x.app.as_deref_mut().unwrap();
        c = c.rotate_left(3) & 0x7f | (c & 4) << 5;
    }
}
fn geste(m: &mut Monde) {
    let g = m.u.octet();
    if bavard() {
        eprintln!("[{:>9} ms] -- geste {} ({:?})", us() / 1000, g % 24, usb::message());
    }
    match g % 24 {
        0 | 1 | 2 => if usb::repondre(true) {
            m.accord = true;
        },
        3 => drop(usb::repondre(false)),
        4 | 5 | 6 => {
            let p = m.u.octet() % PORTS + 1;
            let mut x = machine();
            if x.apps[p as usize - 1].is_none() {
                let a = App::choisir(&mut m.u, p > 4, 0);
                x.brancher(p, a);
            }
        }
        7 => {
            let p = m.u.octet() % PORTS + 1;
            let mut x = machine();
            if x.apps[p as usize - 1].is_some() {
                x.debrancher(p);
            }
        }
        8 => {
            let mut neuf = Some(App::choisir(&mut m.u, false, 3));
            port_de_hub(&mut m.u, &mut |p, ss| if p.app.is_none() && !ss { p.poser(neuf.take(), ss) });
        }
        9 => {
            let mut parti = None;
            port_de_hub(&mut m.u, &mut |p, ss| {
                parti = p.app.take();
                if parti.is_some() {
                    p.poser(None, ss);
                }
            });
            machine().partis.extend(parti.map(|a| *a));
        }
        10 | 11 => {
            let t = 4 + m.u.octet() % 60;
            taper(&[t]);
        }
        12 | 13 => if let Message::Code(c, ..) = usb::message() {
            m.accord = true;
            taper(&c.map(|c| if c == 0 { 0x27 } else { 0x1d + c }));
        },
        14 => {
            m.verrou = !m.verrou;
            usb::verrouiller(m.verrou);
        }
        15 => {
            m.bloque = !m.bloque;
            usb::bloquer(m.bloque);
        }
        16 => {
            m.interne |= g & 128 != 0;
            usb::interne();
        }
        17 => {
            let (n, k) = (m.u.octet(), m.u.octet());
            employer(m, move || publier(n, k));
        }
        18 => {
            let (n, k) = (m.u.octet(), m.u.octet());
            employer(m, move || charger(n, k));
        }
        19 => {
            let (n, k) = (m.u.octet(), m.u.octet());
            employer(m, move || garder(n, k));
        }
        20 | 21 => {
            let (n, k) = (m.u.octet(), m.u.octet());
            employer(m, move || echanger(n, k));
        }
        22 => usb::cle::chercher(m.u.octet() & 1 != 0),
        _ => {}
    }
}

/// Pilote pris en main : il demande ce que l'entrée veut, dans une forme souvent valable.
fn pilote_hostile() -> ! {
    use crate::materiel::IOVA0;
    let e = || machine().e.octet();
    let mut pages = 0;
    let mut dernier = 0;
    while !machine().e.vide() {
        let (g, a, b) = (e(), e(), e());
        let rang = u32::from(a) | u32::from(b & 3) << 8;
        let mot = || (0..8).fold(0u64, |m, _| m << 8 | u64::from(machine().e.octet()));
        let (op, detail, valeur) = match g % 20 {
            0 | 1 => (fil::PAGE, pages, 0),
            2 => (fil::LIRE, u32::from(a) * 4 + if b & 1 == 0 { 0 } else { 0x400 }, 0),
            3 => (fil::ECRIRE32, [0x40, 0x44, 0x78, 0x440, 0x470, 0x3020, 0x3028, 0x2000, 0x2004][a as usize % 9], [0, 1, 2, 4, 5, 32, 0x202, mot()][b as usize % 8]),
            4 => (fil::ECRIRE64, [0x58, 0x70, 0x3030, 0x3038][a as usize % 4], IOVA0 + u64::from(b >> 4) * 4096 + u64::from(b & 15) * 64),
            5 => (fil::PAUSE, 0, u64::from(a) * 1000),
            6 => (fil::ATTENDRE, u32::from(a), 0),
            7 | 8 => (fil::ORDRE, 0, 0),
            // Répond au dernier ordre : même slot.
            9 | 10 | 11 => (fil::AVIS, u32::from(b % 26) | (dernier & 0xff00) as u32 | 0x1_0000, if a & 1 == 0 { 1 } else if a & 2 == 0 { u64::from(a) << 3 } else { mot() }),
            12 => (fil::AVIS, u32::from(b % 26) | u32::from(a) << 8, dernier >> 16),
            13 => (fil::RAPPORT, u32::from(a), mot()),
            14 => (fil::JOURNAL, rang, 0),
            15 => (fil::COMPTES_LIRE, if b > 200 { fil::COMPTES_PAGES } else { rang }, 0),
            16 => {
                // Remise entière des comptes, puis son annonce.
                let n = if b & 7 == 0 { rang } else { 65536 };
                let mut ok = true;
                for k in 0..n {
                    ok = ok && portail(CLE, u64::from(fil::COMPTES_POSER) << 32 | u64::from(k), 0x55).is_ok();
                }
                (fil::AVIS, u32::from(fil::A_COMPTES) | (dernier & 0xff00) as u32, 0)
            }
            17 => (fil::FICHIERS_LIRE, rang, 0),
            18 => {
                for k in 0..rang {
                    if portail(CLE, u64::from(fil::FICHIERS_POSER) << 32 | u64::from(k), 7).is_err() {
                        break;
                    }
                }
                (fil::FICHIERS_POSER, rang, 7)
            }
            _ if b & 1 == 0 => (fil::CLE_LIRE, rang, 0),
            _ => (fil::CLE_POSER, u32::from(a >> 4), 9),
        };
        match portail(CLE, u64::from(op) << 32 | u64::from(detail), valeur) {
            Ok(v) if op == fil::ORDRE && v != 0 => dernier = v,
            Ok(_) => pages += (op == fil::PAGE) as u32,
            Err(_) => sortir(10),
        }
    }
    sortir(0)
}

/// Vrai si `f` tient pour l'un des disques présents, ou si l'un d'eux a menti.
fn tenu(mut f: impl FnMut(&disque::Disque) -> bool) -> bool {
    let mut ok = w().mode != Mode::Appareils;
    machine().chacun(true, &mut |a| {
        ok |= a.menteur;
        if let Genre::Support(s) = &a.genre {
            ok |= f(&s.disque);
        }
    });
    ok
}
/// Ce que l'entrée a dérangé autour de la clé de démarrage : seuls d'autres appareils peuvent
/// mentir, et rien n'a été retiré. Elle doit alors servir, quoi que fassent les autres.
fn sereine(voulu: fn(&Genre) -> bool) -> Option<usize> {
    fn voir(a: &App, honnete: bool, voulu: fn(&Genre) -> bool, n: &mut (u32, bool)) {
        let honnete = honnete && !a.menteur;
        if voulu(&a.genre) {
            n.0 += 1;
            n.1 &= honnete;
        }
        if let Genre::Hub { ports, .. } = &a.genre {
            ports.iter().filter_map(|p| p.app.as_deref()).for_each(|a| voir(a, honnete, voulu, n));
        }
    }
    let m = machine();
    let mut n = (0, true);
    m.apps.iter().flatten().for_each(|a| voir(a, true, voulu, &mut n));
    let w = w();
    // Un remplaçant déjà branché ne sert pas tant que le pilote n'a pas vu partir l'ancien :
    // un hub met un moment à le dire, puis il faut deux pas entiers.
    let vu = w.ordres > 1;
    (n.0 != 0 && n.1 && vu && w.sert && w.fini_a.is_none() && w.mode == Mode::Appareils).then_some(m.partis.len())
}
fn est_support(g: &Genre) -> bool {
    matches!(g, Genre::Support(_))
}
fn est_cle(g: &Genre) -> bool {
    matches!(g, Genre::Cle(_))
}
/// L'échec d'un service n'est permis que si quelque chose l'explique.
fn expliquer(avant: Option<usize>, voulu: fn(&Genre) -> bool, quoi: &str) {
    assert!(avant.is_none() || avant != sereine(voulu), "{quoi} : échec sans cause");
}
fn publier(n: u8, k: u8) {
    let avant = sereine(est_support).filter(|_| usb::comptes::ouverture() != 0);
    let mut b = vec![0u8; usb::comptes::EMPLACEMENT];
    // Peu de pages non vides : la clé n'écrit que celles-là.
    for i in 0..1 + k as usize % 8 {
        b[(i * 37 + n as usize) % 64 * 4096 + k as usize] = n | 1;
    }
    let (moitie, reste) = b.split_at(b.len() / 2);
    if usb::comptes::preparer(0, moitie) && usb::comptes::preparer(moitie.len(), reste) && usb::comptes::publier(n as usize & 1) {
        w().bilan.comptes_ecrits += 1;
        assert!(tenu(|d| d.comptes(n as usize & 1) == b), "comptes confirmés mais absents de la clé");
        let mut lu = vec![0; b.len()];
        assert!(usb::comptes::copier((n as usize & 1) * b.len(), &mut lu) && lu == b, "copie du noyau différente");
    } else {
        expliquer(avant, est_support, "comptes");
    }
}
fn charger(n: u8, k: u8) {
    let Some((o, pages)) = usb::fichiers::ouverte() else { return };
    let premiere = if n > 250 { (pages as u32).wrapping_sub(k.into()) } else { u32::from(n) * 7 };
    let combien = 1 + k as usize % 64;
    let mut lu = Vec::new();
    let avant = sereine(est_support).filter(|_| n <= 250);
    if usb::fichiers::charger(o, premiere.min(u32::MAX - 64), combien, |_, p| lu.push(*p)) {
        w().bilan.fichiers_lus += 1;
        assert_eq!(lu.len(), combien);
        assert!(tenu(|d| lu.iter().enumerate().all(|(i, p)| d.page(premiere as usize + i) == p)), "pages lues différentes de la clé");
    } else {
        expliquer(avant, est_support, "lecture de fichiers");
    }
}
fn garder(n: u8, k: u8) {
    let Some((o, _)) = usb::fichiers::ouverte() else { return };
    let pages: Vec<(u32, [u8; 4096])> = (0..1 + u32::from(k) % 9).map(|i| (u32::from(n) * 5 + i * (1 + u32::from(k >> 6)), [n ^ i as u8; 4096])).collect();
    let avant = sereine(est_support);
    if usb::fichiers::garder(o, pages.iter().map(|(i, p)| (*i, p))) {
        w().bilan.fichiers_ecrits += 1;
        assert!(tenu(|d| pages.iter().all(|(i, p)| d.page(*i as usize) == p)), "pages confirmées mais absentes de la clé");
    } else {
        expliquer(avant, est_support, "écriture de fichiers");
    }
}
fn echanger(n: u8, k: u8) {
    let b = usb::cle::presente();
    if b == 0 {
        return;
    }
    // Première valeur nulle : carte à puce. Autrement, FIDO.
    let mut d = vec![k; 1 + n as usize * if k & 1 == 0 { 1 } else { 8 }];
    d[0] = k & 3;
    if d[0] == 0 {
        d.resize(d.len().clamp(5, 255), 0);
    }
    let avant = sereine(est_cle).filter(|_| k & 0x40 == 0);
    let mut reste = if k & 0x40 != 0 { 3 + n as u32 } else { u32::MAX };
    if usb::cle::echanger(b, &d, || {
        reste -= 1;
        reste != 0
    }).is_some() {
        w().bilan.echanges += 1;
    } else {
        expliquer(avant, est_cle, "clé de sécurité");
    }
}

// --- Appels du pilote ------------------------------------------------------------------

pub fn portail(cle: u64, demande: u64, valeur: u64) -> Result<u64, u64> {
    assert_eq!(cle, CLE);
    avancer(2);
    battre();
    let m = w();
    m.bilan.appels += 1;
    let (op, detail) = ((demande >> 32) as u32, demande as u32);
    match op {
        fil::BASE if m.mode != Mode::Pilote => return Ok(crate::materiel::arene() as u64),
        fil::PAGE => return usb::accorder(0, detail as usize).map(|(_, vue)| vue).map_err(|e| {
            assert!(m.mode != Mode::Appareils, "page refusée : {e:?}");
            1
        }),
        fil::ORDRE => {
            let gel = us() - core::mem::replace(&mut m.dernier_ordre, us());
            m.bilan.gel_ms = m.bilan.gel_ms.max(gel / 1000);
            m.ordres += (us() - m.retrait > RETRAIT_US) as u64;
        }
        fil::AVIS => match detail as u8 {
            fil::A_FAUTE if m.mode == Mode::Appareils => {
                usb::servir(0, demande, valeur).ok();
                panic!("le pilote abandonne : cause {valeur:x}");
            }
            fil::A_BILAN if m.mode == Mode::Appareils => assert!(valeur & 0xffff == 0 && valeur >> 48 == 0, "bilan du contrôleur : {valeur:x}"),
            fil::A_JOURNAL if valeur >> 16 == 0 => m.bilan.journaux += 1,
            fil::A_RECONNU => m.bilan.reconnus += 1,
            fil::A_COMPTES => m.bilan.ouvertures += 1,
            fil::A_ARRIVEE if valeur >> 24 == 1 => m.bilan.hubs += 1,
            fil::A_ACCORD => m.bilan.claviers_admis += valeur as u32 & 1,
            _ => {}
        },
        _ => {}
    }
    let r = usb::servir(0, demande, valeur);
    if let Err(e) = &r {
        // Une demande devenue sans objet est permise si le pilote y survit : le motif du
        // noyau le dira au prochain tic.
        if bavard() {
            eprintln!("[{:>9} ms] refus du noyau : op={op} detail={detail:x} valeur={valeur:x} {e:?}", us() / 1000);
        }
    }
    r.map_err(|_| 1)
}

// --- Essai ---------------------------------------------------------------------------

/// Joue une entrée. Panique au premier défaut.
pub fn jouer(donnees: &[u8]) -> Bilan {
    essai(donnees, Mode::Appareils)
}
pub fn essai(donnees: &[u8], mode: Mode) -> Bilan {
    // Un essai interrompu par un défaut ne laisse rien au suivant.
    let graine = donnees.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ *b as u64).wrapping_mul(0x100_0000_01b3));
    let mut u = Entree::neuve(donnees, 1);
    US.store(0, Relaxed);
    let c = u.octet();
    unsafe {
        *W.0.get() = Some(Monde {
            u, alea: graine, tic: 0, vus: 0, prochaine: 0, sert: false, dans_tic: false, interne: c & 1 == 0, accord: false, verrou: false,
            bloque: false, fini_a: None, dernier_ordre: 0, ordres: 2, retrait: 0, travail: None, mode, bilan: Bilan::default(),
        });
    }
    crate::materiel::installer(Entree::neuve(donnees, 0), mode);
    usb::neuf();
    usb::noter_disque((c & 2 == 0).then_some(disque::GUID));
    usb::connaitre_demarrage();
    for i in 0..40 + u32::from(c >> 5) * 60 {
        usb::journaliser(format_args!("ligne {i} du journal de demarrage"));
    }
    if c & 1 == 0 {
        usb::interne();
    }
    for _ in 0..c >> 2 & 3 {
        let m = w();
        let p = m.u.octet() % PORTS + 1;
        let a = App::choisir(&mut m.u, p > 4, 0);
        machine().brancher(p, a);
    }
    let rids = usb::chercher();
    assert_eq!(rids.len(), 1);
    if let Err(e) = usb::prendre(0, rids[0]) {
        assert!(mode == Mode::Controleur, "prise du contrôleur : {e:?}");
        return Bilan::default();
    }
    usb::remettre(0, PID, CLE);
    assert_eq!(usb::titulaire(PID, CLE), Some(0));
    let m = w();
    (m.sert, m.dernier_ordre) = (true, us());
    let code = match catch_unwind(|| if mode == Mode::Pilote { pilote_hostile() } else { crate::pilote::run() }) {
        Ok(_) => unreachable!(),
        Err(e) => match e.downcast::<Fin>() {
            Ok(f) => f.0,
            Err(e) => resume_unwind(e),
        },
    };
    let motif = usb::surveiller(0);
    let m = w();
    m.sert = false;
    assert!(mode != Mode::Appareils || code == 0 && m.fini_a.is_some(), "le pilote s'arrête seul : code {code}, motif {motif:?}");
    let (saine, pages) = usb::fermer(0).expect("fermeture");
    usb::oublier(0);
    assert!(saine);
    assert!(mode != Mode::Appareils || !machine().epuise && pages.len() < fil::PAGES_MAX, "pages épuisées");
    // Un service en cours doit finir seul, pilote parti.
    let debut = us();
    while w().travail.is_some() {
        dormir(1);
        assert!(us() - debut < 120_000_000, "un service attend un pilote parti");
    }
    let mut b = w().bilan.clone();
    b.duree_ms = us() / 1000;
    crate::materiel::retirer();
    b
}
