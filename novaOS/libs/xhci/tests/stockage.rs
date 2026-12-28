// SPDX-License-Identifier: MIT
//! Tests hôte du stockage : protocole BOT, réponses mensongères, volume abîmé,
//! retrait en cours d'écriture. Le support simulé tient en mémoire et consigne
//! chaque secteur écrit.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use xhci::Erreur;
use xhci::stockage::bot::Bot;
use xhci::stockage::comptes;
use xhci::stockage::fichiers::{self, Zone};
use xhci::stockage::depot::{self, Annonce, Source};
use xhci::stockage::novalogs::{self, FICHIERS, crc32};
use xhci::stockage::scsi::Support;
use xhci::stockage::sha256::Sha256;
use xhci::stockage::uas::Uas;
use xhci::stockage::{Donnees, Motif, Protocole, Tuyaux, Voie};

const S: usize = 512;
const GUID: [u8; 16] = *b"disque-de-l-essa";
/// Partitions de 33 Mio, comme l'image livrée : démarrage puis NOVALOGS.
const PART: usize = 33 * 2048;
const ESP: usize = 2048;
const LOG: usize = ESP + PART;
const TOTAL: usize = 80 * 2048;
const RESERVES: usize = 32;

fn poser(d: &mut [u8], o: usize, b: &[u8]) {
    d[o..o + b.len()].copy_from_slice(b);
}
fn sceller_gpt(d: &mut [u8]) {
    let table = crc32(&d[2 * S..34 * S]);
    let copie = d[2 * S..34 * S].to_vec();
    poser(d, (TOTAL - 33) * S, &copie);
    for (ici, autre, t) in [(1, TOTAL - 1, 2), (TOTAL - 1, 1, TOTAL - 33)] {
        let mut h = vec![0u8; S];
        poser(&mut h, 0, b"EFI PART\0\0\x01\0\x5c\0\0\0");
        for (o, v) in [(24, ici), (32, autre), (40, 34), (48, TOTAL - 34), (72, t)] {
            poser(&mut h, o, &(v as u64).to_le_bytes());
        }
        poser(&mut h, 56, &GUID);
        poser(&mut h, 80, &128u32.to_le_bytes());
        poser(&mut h, 84, &128u32.to_le_bytes());
        poser(&mut h, 88, &table.to_le_bytes());
        let c = crc32(&h[..92]);
        poser(&mut h, 16, &c.to_le_bytes());
        poser(d, ici * S, &h);
    }
}
fn fat() -> usize {
    ((PART - RESERVES + 2) * 4 + S + 7) / (S + 8)
}
fn entree(nom: &[u8; 11], attr: u8, cluster: usize, taille: usize) -> [u8; 32] {
    let mut e = [0; 32];
    e[..11].copy_from_slice(nom);
    e[11] = attr;
    e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    e[28..].copy_from_slice(&(taille as u32).to_le_bytes());
    e
}
/// Image saine à huit emplacements vierges.
fn image() -> Vec<u8> {
    let mut d = vec![0u8; TOTAL * S];
    for (i, (nom, debut)) in [("NOVAOS", ESP), ("NOVALOGS", LOG)].into_iter().enumerate() {
        let o = 2 * S + 128 * i;
        d[o] = 1 + i as u8;
        poser(&mut d, o + 32, &(debut as u64).to_le_bytes());
        poser(&mut d, o + 40, &((debut + PART - 1) as u64).to_le_bytes());
        nom.encode_utf16().enumerate().for_each(|(k, c)| poser(&mut d, o + 56 + 2 * k, &c.to_le_bytes()));
    }
    sceller_gpt(&mut d);
    let b = LOG * S;
    for (o, v) in [(11, 512u16), (14, RESERVES as u16), (510, 0xaa55)] {
        poser(&mut d, b + o, &v.to_le_bytes());
    }
    (d[b + 13], d[b + 16]) = (1, 2);
    for (o, v) in [(32, PART), (36, fat()), (44, 2)] {
        poser(&mut d, b + o, &(v as u32).to_le_bytes());
    }
    poser(&mut d, b + 82, b"FAT32   ");
    let mut table = vec![0x0fff_fff8u32, 0x0fff_ffff, 0x0fff_ffff];
    let adresse = |c: usize| (LOG + RESERVES + 2 * fat() + c - 2) * S;
    poser(&mut d, adresse(2), &entree(b"NOVALOGS   ", 8, 0, 0));
    for i in 0..8 {
        let dossier = table.len();
        table.push(0x0fff_ffff);
        poser(&mut d, adresse(2) + 32 * (i + 1), &entree(format!("BOOT000{}   ", i + 1).as_bytes().try_into().unwrap(), 0x10, dossier, 0));
        for (k, (nom, n)) in FICHIERS.into_iter().enumerate() {
            let premier = table.len();
            (1..n as usize).for_each(|j| table.push((premier + j) as u32));
            table.push(0x0fff_ffff);
            poser(&mut d, adresse(dossier) + 32 * k, &entree(nom, 0, premier, n as usize * S));
        }
    }
    for c in 0..2 {
        for (i, v) in table.iter().enumerate() {
            poser(&mut d, (LOG + RESERVES + c * fat()) * S + 4 * i, &v.to_le_bytes());
        }
    }
    d
}

#[derive(Clone, Default)]
struct Fautes {
    /// Le support disparaît avant ce transfert.
    retrait: Option<usize>,
    /// Modifie le n-ième CSW.
    csw: Option<(usize, fn(&mut Vec<u8>))>,
    capacite: Option<[u8; 8]>,
    inquiry: Option<u8>,
    /// Les adresses se replient au-delà de tant de secteurs.
    repli: Option<usize>,
    /// Écritures acceptées puis perdues, à partir de la n-ième.
    oubli: Option<usize>,
    /// Ne rend que la moitié de chaque lecture, complétée de zéros, et l'avoue.
    moitie: bool,
    court: bool,
    sans_vidage: bool,
    protege: bool,
    /// Échecs « pas prêt » au début, puis un avertissement à la première lecture.
    lent: usize,
    avertit: bool,
}

struct Disque {
    d: Vec<u8>,
    f: Fautes,
    transferts: usize,
    etats: usize,
    ecritures: Vec<usize>,
    vidages: usize,
    sense: [u8; 3],
    a_rendre: VecDeque<Result<Vec<u8>, Erreur>>,
    a_recevoir: Option<([u8; 4], usize, usize)>,
    emis: Option<Result<usize, Erreur>>,
    demande: usize,
}
#[derive(Clone)]
struct Fil(Rc<RefCell<Disque>>);

impl Disque {
    fn csw(&mut self, tag: [u8; 4], reste: usize, etat: u8) {
        let mut c = b"USBS".to_vec();
        c.extend(tag);
        c.extend((reste as u32).to_le_bytes());
        c.push(etat);
        self.etats += 1;
        if let Some((n, f)) = self.f.csw && n == self.etats {
            f(&mut c);
        }
        self.a_rendre.push_back(Ok(c));
    }
    fn refuser(&mut self, tag: [u8; 4], n: usize, sense: [u8; 3]) {
        self.sense = sense;
        if n != 0 {
            self.a_rendre.push_back(Err(Erreur::Stall));
        }
        self.csw(tag, n, 1);
    }
    fn place(&self, lba: usize) -> usize {
        lba % self.f.repli.unwrap_or(usize::MAX)
    }
    fn commande(&mut self, b: &[u8]) {
        assert_eq!((b.len(), &b[..4], b[13]), (31, &b"USBC"[..], 0));
        let tag: [u8; 4] = b[4..8].try_into().unwrap();
        let n = u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize;
        let cdb = &b[15..15 + b[14] as usize];
        let lba = u32::from_be_bytes(cdb[2..6].try_into().unwrap()) as usize;
        let mut rendre = match cdb[0] {
            0 if self.f.lent > 0 => {
                self.f.lent -= 1;
                return self.refuser(tag, n, [2, 4, 1]);
            }
            0 => return self.csw(tag, 0, 0),
            0x12 => vec![self.f.inquiry.unwrap_or(0); 36],
            3 => {
                let mut s = vec![0; 18];
                (s[0], s[2], s[12], s[13]) = (0x70, self.sense[0], self.sense[1], self.sense[2]);
                s
            }
            0x25 => self.f.capacite.map(|c| c.to_vec()).unwrap_or_else(|| {
                let mut c = (self.d.len() as u32 / 512 - 1).to_be_bytes().to_vec();
                c.extend(512u32.to_be_bytes());
                c
            }),
            0x28 if core::mem::take(&mut self.f.avertit) => return self.refuser(tag, n, [6, 0x29, 0]),
            0x28 => {
                assert_eq!(n, cdb[8] as usize * S);
                let mut r = vec![];
                (0..n / S).for_each(|k| {
                    let p = self.place(lba + k) * S;
                    r.extend(self.d.get(p..p + S).unwrap_or(&[0; S]))
                });
                r
            }
            0x2a => {
                self.a_recevoir = Some((tag, lba, n));
                return;
            }
            0x35 if self.f.sans_vidage => return self.refuser(tag, n, [5, 0x20, 0]),
            0x35 => {
                self.vidages += 1;
                return self.csw(tag, 0, 0);
            }
            x => panic!("commande {x:02x}"),
        };
        let mut reste = 0;
        if self.f.moitie && cdb[0] == 0x28 {
            rendre[n / 2..].fill(0);
            reste = n / 2;
        }
        if self.f.court && cdb[0] == 0x28 {
            rendre.truncate(n / 2);
        }
        self.a_rendre.push_back(Ok(rendre));
        self.csw(tag, reste, 0);
    }
    fn donnees(&mut self, b: &[u8]) {
        let (tag, lba, n) = self.a_recevoir.take().unwrap();
        assert_eq!(b.len(), n);
        for (k, s) in b.chunks(S).enumerate() {
            self.ecritures.push(lba + k);
            if self.f.oubli.is_none_or(|o| self.ecritures.len() < o) {
                let p = self.place(lba + k) * S;
                self.d[p..p + S].copy_from_slice(s);
            }
        }
        self.csw(tag, 0, 0);
    }
    fn passer(&mut self) -> Result<(), Erreur> {
        self.transferts += 1;
        if self.f.retrait.is_some_and(|r| self.transferts > r) { Err(Erreur::Deconnecte) } else { Ok(()) }
    }
}
impl Tuyaux for Fil {
    fn recevoir(&mut self, v: Voie, n: usize) -> Result<(), Erreur> {
        assert_eq!(v, Voie::Entree);
        let mut d = self.0.borrow_mut();
        d.demande = n;
        d.passer()
    }
    fn emettre(&mut self, v: Voie, b: &[u8]) -> Result<(), Erreur> {
        assert_eq!(v, Voie::Sortie);
        let mut d = self.0.borrow_mut();
        d.passer()?;
        d.emis = Some(Ok(b.len()));
        if d.f.protege && let Some((tag, _, n)) = d.a_recevoir.take() {
            d.emis = Some(Err(Erreur::Stall));
            d.sense = [7, 0x27, 0];
            d.csw(tag, n, 1);
        } else if d.a_recevoir.is_some() {
            d.donnees(b)
        } else {
            d.commande(b)
        }
        Ok(())
    }
    fn attendre(&mut self, v: Voie, b: &mut [u8]) -> Result<usize, Erreur> {
        let mut d = self.0.borrow_mut();
        if v == Voie::Sortie {
            return d.emis.take().unwrap();
        }
        let r = d.a_rendre.pop_front().unwrap_or(Err(Erreur::Delai("transfert")))?;
        if r.len() > d.demande {
            return Err(Erreur::Completion(3)); // débordement
        }
        b[..r.len()].copy_from_slice(&r);
        Ok(r.len())
    }
    fn lever(&mut self, _: Voie) -> Result<(), Erreur> {
        Ok(())
    }
    fn pause_ms(&mut self, _: u32) -> Result<(), Erreur> {
        Ok(())
    }
}

struct Journal(Vec<u8>);
impl Source for Journal {
    fn longueur(&self) -> usize {
        self.0.len()
    }
    fn lire(&mut self, p: usize, b: &mut [u8]) -> Result<(), Motif> {
        b.copy_from_slice(&self.0[p..p + b.len()]);
        Ok(())
    }
}

fn disque(d: Vec<u8>, f: Fautes) -> Fil {
    Fil(Rc::new(RefCell::new(Disque {
        d,
        f,
        transferts: 0,
        etats: 0,
        ecritures: vec![],
        vidages: 0,
        sense: [0; 3],
        a_rendre: VecDeque::new(),
        a_recevoir: None,
        emis: None,
        demande: 0,
    })))
}
const ANNONCE: Annonce = Annonce { disque: GUID, session: [7; 16], version: "0.26.1" };
fn deposer(f: &Fil) -> Result<depot::Depot, Motif> {
    let journal: Vec<u8> = (0..9000).map(|i| b'a' + (i % 23) as u8).collect();
    depot::deposer(&mut Support::ouvrir(Bot::neuf(f.clone()))?, &ANNONCE, &mut Journal(journal))
}
fn zones(f: &Fil) -> [Option<novalogs::Zones>; 8] {
    novalogs::localiser(&mut Support::ouvrir(Bot::neuf(f.clone())).unwrap(), &GUID).unwrap().emplacements
}
/// Rien d'écrit hors des fichiers de cet emplacement.
fn cantonne(f: &Fil, n: usize) {
    let z = zones(&disque(image(), Fautes::default()))[n - 1].unwrap();
    for &l in &f.0.borrow().ecritures {
        assert!(z.iter().any(|z| l as u64 >= z.lba && (l as u64) < z.lba + z.blocs), "secteur {l} hors emplacement");
    }
}
fn refuse(f: Fautes, m: Motif) -> Fil {
    let d = disque(image(), f);
    assert_eq!(deposer(&d).err(), Some(m));
    cantonne(&d, 1);
    d
}

#[test]
fn sha256_du_nist() {
    let h = |b: &[u8]| {
        let mut h = Sha256::default();
        b.chunks(37).for_each(|c| h.ajouter(c));
        h.finir().iter().map(|o| format!("{o:02x}")).collect::<String>()
    };
    assert_eq!(h(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
    assert_eq!(h(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(h(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
    assert_eq!(h(&vec![b'a'; 1_000_000]), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
}

#[test]
fn huit_depots_puis_plein() {
    let f = disque(image(), Fautes::default());
    for n in 1..=8 {
        f.0.borrow_mut().ecritures.clear();
        let d = deposer(&f).unwrap();
        assert_eq!((d.emplacement as usize, d.durable), (n, true));
        cantonne(&f, n);
        let z = zones(&f)[n - 1].unwrap();
        let d = f.0.borrow();
        let lire = |k: usize| &d.d[z[k].lba as usize * S..][..z[k].blocs as usize * S];
        assert_eq!(&lire(1)[..3], b"abc");
        assert!(lire(1)[9000..].iter().all(|&o| o == 0));
        let texte = std::str::from_utf8(lire(3)).unwrap();
        assert!(texte.contains(&format!("BOOT000{n}")) && texte.contains("\"JOURNAL.TXT\":9000"));
        assert!(std::str::from_utf8(lire(4)).unwrap().contains("  COLLECTE.BIN\n"));
    }
    assert!(f.0.borrow().vidages > 0);
    let avant = f.0.borrow().d.clone();
    assert_eq!(deposer(&f).err(), Some(Motif::Plein));
    assert!(f.0.borrow().d == avant);
}

#[test]
fn retrait_a_chaque_transfert() {
    let sain = disque(image(), Fautes::default());
    deposer(&sain).unwrap();
    let total = sain.0.borrow().transferts;
    let z = zones(&sain)[0].unwrap();
    let sceau = z[4].lba as usize;
    let mut avec = 0;
    // Pas à pas autour des écritures, plus large pendant la recherche.
    let debut = total - 400;
    for n in (0..debut).step_by(97).chain(debut..total) {
        let f = disque(image(), Fautes { retrait: Some(n), ..Default::default() });
        assert_eq!(deposer(&f).err(), Some(Motif::Retire), "transfert {n}");
        cantonne(&f, 1);
        let ecrit = !f.0.borrow().ecritures.is_empty();
        let scelle = f.0.borrow().ecritures.contains(&sceau);
        avec += scelle as usize;
        // Rebranché : un emplacement entamé n'est jamais repris.
        f.0.borrow_mut().f.retrait = None;
        f.0.borrow_mut().a_rendre.clear();
        f.0.borrow_mut().a_recevoir = None;
        if n % 16 == 0 {
            assert_eq!(deposer(&f).unwrap().emplacement, 1 + ecrit as u8);
        }
    }
    assert!(avec > 0);
}

#[test]
fn etat_mensonger() {
    let cas: [(fn(&mut Vec<u8>), Motif); 7] = [
        (|c| c[0] = b'X', Motif::Reponse),
        (|c| c[4] ^= 1, Motif::Reponse),
        (|c| c[12] = 2, Motif::Reponse),
        (|c| c[8..12].fill(0xff), Motif::Reponse),
        (|c| c.truncate(12), Motif::Reponse),
        (|c| c.push(0), Motif::Transport),
        (|c| c.clear(), Motif::Reponse),
    ];
    let sain = disque(image(), Fautes::default());
    deposer(&sain).unwrap();
    let total = sain.0.borrow().etats;
    for (f, m) in cas {
        for n in [1, 2, 3, 10, total - 20, total - 1] {
            refuse(Fautes { csw: Some((n, f)), ..Default::default() }, m);
        }
    }
}

#[test]
fn supports_mensongers() {
    let c = |dernier: u32, taille: u32| {
        let mut c = [0; 8];
        c[..4].copy_from_slice(&dernier.to_be_bytes());
        c[4..].copy_from_slice(&taille.to_be_bytes());
        Some(c)
    };
    let d = Fautes::default;
    refuse(Fautes { inquiry: Some(5), ..d() }, Motif::PasUnDisque);
    refuse(Fautes { inquiry: Some(0x20), ..d() }, Motif::PasUnDisque);
    refuse(Fautes { capacite: c(u32::MAX, 512), ..d() }, Motif::Capacite);
    refuse(Fautes { capacite: c(0, 512), ..d() }, Motif::Capacite);
    for t in [0, 1, 511, 4096, u32::MAX] {
        refuse(Fautes { capacite: c(1000, t), ..d() }, Motif::Secteurs);
    }
    // Plus petit que son image : la table de partitions en sort.
    refuse(Fautes { capacite: c(TOTAL as u32 - 2, 512), ..d() }, Motif::Partitions);
    refuse(Fautes { capacite: c(10, 512), ..d() }, Motif::Partitions);
    // Plus grand qu'annoncé par l'image : admis, c'est une petite image sur une grande clé.
    let f = disque(image(), Fautes { capacite: c(TOTAL as u32 * 8, 512), ..d() });
    assert!(deposer(&f).is_ok());
    cantonne(&f, 1);
    // Mémoire plus petite qu'annoncée : repliée, elle n'a pas la copie de fin.
    let f = refuse(Fautes { repli: Some(LOG + 4096), ..d() }, Motif::Partitions);
    assert!(f.0.borrow().ecritures.is_empty());
    let f = refuse(Fautes { oubli: Some(1), ..d() }, Motif::Relecture);
    assert!(f.0.borrow().ecritures.len() <= 8);
    refuse(Fautes { moitie: true, ..d() }, Motif::Reponse);
    refuse(Fautes { court: true, ..d() }, Motif::Reponse);
    refuse(Fautes { protege: true, ..d() }, Motif::Protege);
    refuse(Fautes { lent: 1000, ..d() }, Motif::JamaisPret);
    let f = disque(image(), Fautes { sans_vidage: true, lent: 5, avertit: true, ..d() });
    assert!(!deposer(&f).unwrap().durable);
}

#[test]
fn autre_support_ou_volume_abime() {
    let essai = |g: &dyn Fn(&mut Vec<u8>), m: Motif| {
        let mut d = image();
        g(&mut d);
        let f = disque(d, Fautes::default());
        assert_eq!(deposer(&f).err(), Some(m));
        assert!(f.0.borrow().ecritures.is_empty());
    };
    let autre = Annonce { disque: [9; 16], ..ANNONCE };
    let f = disque(image(), Fautes::default());
    let r = depot::deposer(&mut Support::ouvrir(Bot::neuf(f.clone())).unwrap(), &autre, &mut Journal(vec![1]));
    assert_eq!((r.err(), f.0.borrow().ecritures.len()), (Some(Motif::AutreSupport), 0));
    essai(&|d| d.fill(0), Motif::Partitions);
    essai(&|d| d[S + 60] ^= 1, Motif::Partitions);
    essai(&|d| d[(TOTAL - 1) * S + 60] ^= 1, Motif::Partitions);
    essai(&|d| d[2 * S + 128 * 9] = 1, Motif::Partitions);
    let part = |d: &mut Vec<u8>, i: usize, debut: usize, fin: usize| {
        poser(d, 2 * S + 128 * i + 32, &(debut as u64).to_le_bytes());
        poser(d, 2 * S + 128 * i + 40, &(fin as u64).to_le_bytes());
        sceller_gpt(d);
    };
    essai(&|d| part(d, 0, ESP, LOG), Motif::Partitions); // recouvrement
    essai(&|d| part(d, 1, LOG, TOTAL), Motif::Partitions);
    essai(&|d| part(d, 1, LOG, usize::MAX), Motif::Partitions);
    essai(&|d| part(d, 1, 1, LOG), Motif::Partitions);
    essai(&|d| part(d, 1, LOG, LOG + 5000), Motif::Volume);
    essai(
        &|d| {
            d[2 * S + 128 + 56] = b'X';
            sceller_gpt(d)
        },
        Motif::SansNovalogs,
    );
    let b = LOG * S;
    for (o, v) in [(11, 1), (13, 3), (13, 0), (14, 0), (16, 0), (16, 9), (35, 0xff), (39, 0xff), (47, 0xff), (82, b'X'), (510, 0)] {
        essai(&|d| d[b + o] = v, Motif::Volume);
    }
    let f1 = b + RESERVES * S;
    essai(&|d| d[f1 + 4 * 10] ^= 1, Motif::Volume); // chaîne non contiguë
    essai(&|d| poser(d, f1 + 4 * 67, &68u32.to_le_bytes()), Motif::Volume); // plus longue que le fichier
    let racine = b + (RESERVES + 2 * fat()) * S;
    essai(&|d| d[racine + 32 + 26] = 0xf0, Motif::Volume);
    essai(&|d| d[racine + S + 28] ^= 1, Motif::Volume); // taille du rapport
    essai(&|d| d[racine + S + 32 + 26] = d[racine + S + 26], Motif::Volume);
    essai(&|d| d[racine + 32..racine + 32 * 9].chunks_mut(32).for_each(|e| e[0] = 0xe5), Motif::SansNovalogs);
}

/// Octets modifiés au hasard dans les tables : jamais une écriture hors de la
/// partition, jamais une panique.
#[test]
fn tables_au_hasard() {
    let sain = image();
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut hasard = |n: usize| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as usize % n
    };
    let b = LOG * S;
    let regions = [(b, 90), (b + RESERVES * S, 4 * 2300), (b + (RESERVES + 2 * fat()) * S, 288), (b + (RESERVES + 2 * fat() + 1) * S, 160)];
    let mut reussis = 0;
    for _ in 0..150 {
        let mut d = sain.clone();
        for _ in 0..1 + hasard(3) {
            let (o, n) = regions[hasard(4)];
            let (o, v) = (o + hasard(n), hasard(256) as u8);
            d[o] = v;
        }
        let f = disque(d, Fautes::default());
        reussis += deposer(&f).is_ok() as usize;
        for &l in &f.0.borrow().ecritures {
            assert!((LOG + RESERVES + 2 * fat()..LOG + PART).contains(&l));
        }
    }
    assert!(reussis < 150);
}

/// Un support abandonné ne sert plus, même s'il se remet à répondre.
#[test]
fn abandon_definitif() {
    let f = disque(image(), Fautes { csw: Some((1, |c| c[4] ^= 1)), ..Default::default() });
    let mut b = Bot::neuf(f.clone());
    let mut lu = [0; 36];
    assert_eq!(b.executer(&[0x12, 0, 0, 0, 36, 0], Donnees::Entree(&mut lu)), Err(Motif::Reponse));
    let n = f.0.borrow().transferts;
    assert_eq!(b.executer(&[0; 6], Donnees::Rien), Err(Motif::Transport));
    assert_eq!(f.0.borrow().transferts, n);
    let essai = |cdb: &[u8], n: usize| Bot::neuf(f.clone()).executer(cdb, Donnees::Sortie(&vec![0; n]));
    assert_eq!((essai(&[0; 6], 4097), essai(&[0; 16], 0)), (Err(Motif::Bornes), Err(Motif::Bornes)));
}

// --- UAS ---------------------------------------------------------------------------

/// Même disque, derrière le protocole UAS, avec ou sans flux.
struct FilUas {
    d: Fil,
    flux: bool,
    etats: VecDeque<Vec<u8>>,
    lecture: Option<Vec<u8>>,
    avance: Option<Vec<u8>>,
    /// Modifie le n-ième message d'état.
    ment: Option<(usize, fn(&mut Vec<u8>))>,
    messages: usize,
    sortie: usize,
}
impl FilUas {
    fn neuf(d: &Fil, flux: bool) -> Self {
        Self { d: d.clone(), flux, etats: VecDeque::new(), lecture: None, avance: None, ment: None, messages: 0, sortie: 0 }
    }
    fn dire(&mut self, mut m: Vec<u8>) {
        self.messages += 1;
        if let Some((n, f)) = self.ment && n == self.messages {
            f(&mut m);
        }
        self.etats.push_back(m);
    }
    fn conclure(&mut self) {
        let (csw, sense) = {
            let mut d = self.d.0.borrow_mut();
            (d.a_rendre.pop_front().unwrap().unwrap(), d.sense)
        };
        let echec = csw[12] != 0;
        let mut m = vec![3, 0, csw[4], csw[5], 0, 0, if echec { 2 } else { 0 }];
        m.resize(16, 0);
        if echec {
            m[15] = 18;
            let mut s = [0; 18];
            (s[0], s[2], s[12], s[13]) = (0x70, sense[0], sense[1], sense[2]);
            m.extend(s);
        }
        self.dire(m);
    }
    fn ecrire(&mut self, b: &[u8]) {
        self.d.0.borrow_mut().donnees(b);
        self.conclure();
    }
}
impl Tuyaux for FilUas {
    fn recevoir(&mut self, v: Voie, _: usize) -> Result<(), Erreur> {
        assert!(matches!(v, Voie::Entree | Voie::Etats));
        self.d.0.borrow_mut().passer()
    }
    fn emettre(&mut self, v: Voie, b: &[u8]) -> Result<(), Erreur> {
        self.d.0.borrow_mut().passer()?;
        if v == Voie::Sortie {
            self.sortie = b.len();
            if self.flux { self.avance = Some(b.to_vec()) } else { self.ecrire(b) }
            return Ok(());
        }
        assert_eq!((v, b.len(), b[0]), (Voie::Commandes, 32, 1));
        let n = match b[16] {
            0x12 => 36,
            0x25 => 8,
            0x28 | 0x2a => b[24] as usize * S,
            _ => 0,
        };
        let mut cbw = b"USBC".to_vec();
        cbw.extend([b[2], b[3], 0, 0]);
        cbw.extend((n as u32).to_le_bytes());
        cbw.extend([0, 0, 10]);
        cbw.extend(&b[16..32]);
        self.d.0.borrow_mut().commande(&cbw);
        if self.d.0.borrow().a_recevoir.is_some() {
            if self.d.0.borrow().f.protege {
                let mut d = self.d.0.borrow_mut();
                let (tag, ..) = d.a_recevoir.take().unwrap();
                d.sense = [7, 0x27, 0];
                d.csw(tag, n, 1);
            } else if self.flux {
                let b = self.avance.take().unwrap();
                self.ecrire(&b);
                return Ok(());
            } else {
                self.dire(vec![7, 0, b[2], b[3]]);
                return Ok(());
            }
        } else if n != 0 {
            let r = self.d.0.borrow_mut().a_rendre.pop_front().unwrap();
            if let Ok(l) = r {
                self.lecture = Some(l);
                if !self.flux {
                    self.dire(vec![6, 0, b[2], b[3]]);
                }
            }
        }
        self.conclure();
        Ok(())
    }
    fn attendre(&mut self, v: Voie, b: &mut [u8]) -> Result<usize, Erreur> {
        let m = match v {
            Voie::Commandes => return Ok(32),
            Voie::Sortie => return Ok(self.sortie),
            Voie::Entree => self.lecture.take(),
            Voie::Etats => self.etats.pop_front(),
        }
        .ok_or(Erreur::Delai("transfert"))?;
        b[..m.len()].copy_from_slice(&m);
        Ok(m.len())
    }
    fn lever(&mut self, _: Voie) -> Result<(), Erreur> {
        unreachable!("aucun arrêt n'est levé en UAS")
    }
    fn pause_ms(&mut self, _: u32) -> Result<(), Erreur> {
        Ok(())
    }
}
fn deposer_uas(f: FilUas) -> Result<depot::Depot, Motif> {
    let flux = f.flux;
    depot::deposer(&mut Support::ouvrir(Uas::neuf(f, flux))?, &ANNONCE, &mut Journal(vec![b'x'; 9000]))
}

#[test]
fn uas_depose_et_echoue_comme_bot() {
    for flux in [false, true] {
        let f = disque(image(), Fautes::default());
        for n in 1..=2 {
            f.0.borrow_mut().ecritures.clear();
            assert_eq!(deposer_uas(FilUas::neuf(&f, flux)).unwrap().emplacement, n);
            cantonne(&f, n as usize);
        }
        let essai = |x: Fautes, m: Motif| {
            let f = disque(image(), x);
            assert_eq!(deposer_uas(FilUas::neuf(&f, flux)).err(), Some(m));
            cantonne(&f, 1);
        };
        essai(Fautes { protege: true, ..Default::default() }, Motif::Protege);
        essai(Fautes { court: true, ..Default::default() }, Motif::Reponse);
        essai(Fautes { oubli: Some(1), ..Default::default() }, Motif::Relecture);
        essai(Fautes { inquiry: Some(5), ..Default::default() }, Motif::PasUnDisque);
        let f = disque(image(), Fautes { sans_vidage: true, lent: 3, ..Default::default() });
        assert!(!deposer_uas(FilUas::neuf(&f, flux)).unwrap().durable);
    }
}

#[test]
fn uas_etats_mensongers_et_retraits() {
    let ment: [fn(&mut Vec<u8>); 7] =
        [|m| m[0] = 4, |m| m[0] = 0, |m| m[3] ^= 0x40, |m| m[2] ^= 1, |m| m.truncate(3), |m| m.clear(), |m| m[0] = 7];
    for flux in [false, true] {
        let sain = disque(image(), Fautes::default());
        let mut s = FilUas::neuf(&sain, flux);
        s.ment = Some((usize::MAX, |_| ()));
        deposer_uas(s).unwrap();
        let total = sain.0.borrow().transferts;
        for f in ment {
            for n in [1, 2, 3, 5, 40, 200] {
                let d = disque(image(), Fautes::default());
                let mut u = FilUas::neuf(&d, flux);
                u.ment = Some((n, f));
                assert_eq!(deposer_uas(u).err(), Some(Motif::Reponse), "message {n}");
                assert!(d.0.borrow().ecritures.is_empty());
            }
        }
        for n in (0..total).step_by(61).chain(total - 60..total) {
            let d = disque(image(), Fautes { retrait: Some(n), ..Default::default() });
            assert_eq!(deposer_uas(FilUas::neuf(&d, flux)).err(), Some(Motif::Retire));
            cantonne(&d, 1);
        }
    }
}

/// Descripteurs : rôles, sens, tailles et flux exigés.
#[test]
fn uas_descripteurs() {
    use xhci::usb;
    let ep = |a: u8, mps: u16, role: u8, flux: Option<u8>| {
        let m = mps.to_le_bytes();
        let mut d = vec![7, 5, a, 2, m[0], m[1], 0];
        flux.iter().for_each(|f| d.extend([6, 0x30, 15, *f, 0, 0]));
        d.extend([4, 0x24, role, 0]);
        d
    };
    let config = |eps: &[Vec<u8>], alt: u8, proto: u8| {
        let mut d = vec![9, 4, 0, 0, 0, 8, 6, 0x50, 0, 9, 4, 0, alt, eps.len() as u8, 8, 6, proto, 0];
        eps.iter().for_each(|e| d.extend(e));
        d
    };
    let bons = |mps, f: Option<u8>| vec![ep(0x04, mps, 1, f.map(|_| 0)), ep(0x83, mps, 2, f), ep(0x81, mps, 3, f), ep(0x02, mps, 4, f)];
    let s = usb::uas(&config(&bons(512, None), 1, 0x62), 3).unwrap();
    assert_eq!((s.alternative, s.voies.map(|e| e.adresse)), (1, [0x81, 0x02, 0x04, 0x83]));
    let s = usb::uas(&config(&bons(1024, Some(5)), 1, 0x62), 4).unwrap();
    assert_eq!(s.voies.map(|e| (e.flux, e.rafale)), [(5, 15), (5, 15), (0, 15), (5, 15)]);
    let refus = |c: &[u8], v| assert_eq!(usb::uas(c, v), None);
    refus(&config(&bons(1024, Some(0)), 1, 0x62), 4);
    refus(&config(&bons(1024, None), 1, 0x62), 4);
    refus(&config(&bons(1024, None), 1, 0x62), 3);
    refus(&config(&bons(512, None), 1, 0x61), 3);
    refus(&config(&bons(512, None), 1, 0x62), 1);
    for i in 0..4 {
        let mut e = bons(512, None);
        e[i][2] ^= 0x80; // sens
        refus(&config(&e, 1, 0x62), 3);
        let mut e = bons(512, None);
        e[i][9] = e[(i + 1) % 4][9]; // rôle en double
        refus(&config(&e, 1, 0x62), 3);
        let mut e = bons(512, None);
        e.remove(i);
        refus(&config(&e, 1, 0x62), 3);
    }
    let mut e = bons(512, None);
    e[1][2] = 0x81; // adresse en double
    refus(&config(&e, 1, 0x62), 3);
    let c = config(&bons(512, None), 1, 0x62);
    (0..c.len()).for_each(|n| drop(usb::uas(&c[..n], 3)));
    refus(&[9, 4, 0, 1, 4, 8, 6, 0x62, 0, 0, 0, 200, 5], 3);
}

/// Partition des comptes, entre la fin de NOVALOGS et la copie de la table.
const CPT: usize = LOG + PART;
const BLOCS: usize = comptes::EMPLACEMENT / S;
fn avec_comptes(blocs: usize) -> Vec<u8> {
    let mut d = image();
    let o = 2 * S + 128 * 2;
    d[o] = 3;
    poser(&mut d, o + 32, &(CPT as u64).to_le_bytes());
    poser(&mut d, o + 40, &((CPT + blocs - 1) as u64).to_le_bytes());
    comptes::NOM.encode_utf16().enumerate().for_each(|(k, c)| poser(&mut d, o + 56 + 2 * k, &c.to_le_bytes()));
    (0..2 * comptes::EMPLACEMENT).for_each(|i| d[CPT * S + i] = (i / 7) as u8);
    sceller_gpt(&mut d);
    d
}
fn lire_comptes(f: &Fil) -> Result<Option<Vec<u8>>, Motif> {
    let mut v = vec![];
    let mut s = Support::ouvrir(Bot::neuf(f.clone()))?;
    let Some(z) = comptes::localiser(&mut s, &GUID)? else { return Ok(None) };
    comptes::lire(&mut s, &z, &mut |p, b| {
        assert_eq!(p, v.len());
        v.extend(b);
        Ok(())
    })?;
    Ok(Some(v))
}
fn zone_comptes(f: &Fil) -> Result<comptes::Zone, Motif> {
    comptes::localiser(&mut Support::ouvrir(Bot::neuf(f.clone()))?, &GUID)?.ok_or(Motif::Partitions)
}
fn poser_comptes(f: &Fil, z: &comptes::Zone, n: usize, pages: u64, v: Vec<u8>) -> Result<bool, Motif> {
    comptes::ecrire(&mut comptes::reprendre(Bot::neuf(f.clone()), z, &GUID)?, z, n, pages, &mut Journal(v))
}
fn ecrire_comptes(f: &Fil, n: usize) -> Result<bool, Motif> {
    poser_comptes(f, &zone_comptes(f)?, n, u64::MAX, vec![0xa5; comptes::EMPLACEMENT])
}
#[test]
fn comptes_seuls_les_blocs_changes() {
    let f = disque(avec_comptes(2 * BLOCS), Fautes::default());
    ecrire_comptes(&f, 1).unwrap();
    f.0.borrow_mut().ecritures.clear();
    let mut v = vec![0xa5; comptes::EMPLACEMENT];
    (v[3], v[9 * 4096]) = (1, 2);
    let ou = zone_comptes(&f).unwrap();
    let avant = f.0.borrow().transferts;
    assert_eq!(poser_comptes(&f, &ou, 1, 1 | 1 << 8 | 1 << 9, v.clone()), Ok(true));
    // Quinze commandes de trois transferts au plus, au lieu de deux cents.
    assert!(f.0.borrow().transferts - avant <= 45, "{}", f.0.borrow().transferts - avant);
    assert_eq!(poser_comptes(&f, &ou, 1, 0, v.clone()), Err(Motif::Bornes));
    let z = CPT + BLOCS;
    let attendus: Vec<_> = (z..z + 8).chain(z + 72..z + 80).collect();
    assert_eq!(f.0.borrow().ecritures, attendus);
    assert!(f.0.borrow().d[z * S..][..comptes::EMPLACEMENT] == v);
}
fn comptes_cantonnes(f: &Fil, n: usize) {
    let z = CPT + n * BLOCS..CPT + (n + 1) * BLOCS;
    assert!(f.0.borrow().ecritures.iter().all(|l| z.contains(l)));
}

#[test]
fn comptes_lus_puis_ecrits() {
    assert_eq!(lire_comptes(&disque(image(), Fautes::default())), Ok(None));
    let f = disque(avec_comptes(2 * BLOCS), Fautes::default());
    let avant = lire_comptes(&f).unwrap().unwrap();
    assert!(avant == f.0.borrow().d[CPT * S..][..2 * comptes::EMPLACEMENT]);
    for n in 0..2 {
        f.0.borrow_mut().ecritures.clear();
        assert_eq!(ecrire_comptes(&f, n), Ok(true));
        comptes_cantonnes(&f, n);
        assert_eq!(f.0.borrow().ecritures.len(), BLOCS);
    }
    assert!(lire_comptes(&f).unwrap().unwrap().iter().all(|o| *o == 0xa5));
    assert_eq!(ecrire_comptes(&f, 2), Err(Motif::Bornes));
    // Le journal se dépose toujours, à côté des comptes.
    f.0.borrow_mut().ecritures.clear();
    assert_eq!(deposer(&f).unwrap().emplacement, 1);
    cantonne(&f, 1);
    let f = disque(avec_comptes(2 * BLOCS), Fautes { sans_vidage: true, ..Default::default() });
    assert_eq!(ecrire_comptes(&f, 1), Ok(false));
}

#[test]
fn comptes_refuses() {
    for blocs in [BLOCS, 2 * BLOCS - 1, 2 * BLOCS + 1] {
        let f = disque(avec_comptes(blocs), Fautes::default());
        assert_eq!((lire_comptes(&f), ecrire_comptes(&f, 0)), (Err(Motif::Partitions), Err(Motif::Partitions)));
        assert!(f.0.borrow().ecritures.is_empty());
    }
    let f = disque(image(), Fautes::default());
    assert_eq!(ecrire_comptes(&f, 0), Err(Motif::Partitions));
    let mut d = avec_comptes(2 * BLOCS);
    poser(&mut d, S + 56, &[9; 16]);
    poser(&mut d, (TOTAL - 1) * S + 56, &[9; 16]);
    for l in [1, TOTAL - 1] {
        d[l * S + 16..l * S + 20].fill(0);
        let c = crc32(&d[l * S..l * S + 92]);
        poser(&mut d, l * S + 16, &c.to_le_bytes());
    }
    let f = disque(d, Fautes::default());
    assert_eq!((lire_comptes(&f), ecrire_comptes(&f, 0)), (Err(Motif::AutreSupport), Err(Motif::AutreSupport)));
    assert!(f.0.borrow().ecritures.is_empty());
    let f = disque(avec_comptes(2 * BLOCS), Fautes { oubli: Some(BLOCS), ..Default::default() });
    assert_eq!(ecrire_comptes(&f, 0), Err(Motif::Relecture));
    let f = disque(avec_comptes(2 * BLOCS), Fautes { protege: true, ..Default::default() });
    assert_eq!(ecrire_comptes(&f, 0), Err(Motif::Protege));
}

#[test]
fn comptes_retrait_en_cours() {
    let sain = disque(avec_comptes(2 * BLOCS), Fautes::default());
    ecrire_comptes(&sain, 1).unwrap();
    let (total, avant) = (sain.0.borrow().transferts, avec_comptes(2 * BLOCS));
    for n in (0..total).step_by(5) {
        let f = disque(avant.clone(), Fautes { retrait: Some(n), ..Default::default() });
        assert_eq!(ecrire_comptes(&f, 1), Err(Motif::Retire), "transfert {n}");
        comptes_cantonnes(&f, 1);
        // L'autre emplacement garde ses octets.
        assert!(f.0.borrow().d[..(CPT + BLOCS) * S] == avant[..(CPT + BLOCS) * S]);
    }
}

/// Partition des fichiers, après celle des comptes.
const FIC: usize = CPT + 2 * BLOCS;
fn avec_fichiers(secteurs: usize) -> Vec<u8> {
    let mut d = avec_comptes(2 * BLOCS);
    let o = 2 * S + 128 * 3;
    d[o] = 4;
    poser(&mut d, o + 32, &(FIC as u64).to_le_bytes());
    poser(&mut d, o + 40, &((FIC + secteurs - 1) as u64).to_le_bytes());
    fichiers::NOM.encode_utf16().enumerate().for_each(|(k, c)| poser(&mut d, o + 56 + 2 * k, &c.to_le_bytes()));
    sceller_gpt(&mut d);
    d
}
fn zone(f: &Fil) -> Result<Option<Zone>, Motif> {
    fichiers::localiser(&mut Support::ouvrir(Bot::neuf(f.clone()))?, &GUID)
}
fn garder(f: &Fil, z: &Zone, pages: &[(u64, u8)]) -> Result<bool, Motif> {
    let mut s = fichiers::reprendre(Bot::neuf(f.clone()), z, &GUID)?;
    fichiers::ecrire(&mut s, z, pages.len(), &mut |k, b| {
        b.fill(pages[k].1);
        Ok(pages[k].0)
    })
}
const PETITE: usize = 8 * fichiers::PAGES_MIN as usize;

#[test]
fn fichiers_dans_leur_partition() {
    assert_eq!(zone(&disque(avec_comptes(2 * BLOCS), Fautes::default())), Ok(None));
    let f = disque(avec_fichiers(PETITE), Fautes::default());
    let z = zone(&f).unwrap().unwrap();
    assert_eq!(z.pages(), fichiers::PAGES_MIN);
    let vidages = f.0.borrow().vidages;
    assert_eq!(garder(&f, &z, &[(0, 1), (7, 2), (z.pages() - 1, 3)]), Ok(true));
    // Un seul vidage pour le lot, et rien hors des trois pages.
    assert_eq!(f.0.borrow().vidages, vidages + 1);
    let attendus: Vec<_> = [0, 7, PETITE / 8 - 1].iter().flat_map(|p| FIC + 8 * p..FIC + 8 * p + 8).collect();
    assert_eq!(f.0.borrow().ecritures, attendus);
    let mut lues = vec![];
    let mut s = fichiers::reprendre(Bot::neuf(f.clone()), &z, &GUID).unwrap();
    fichiers::lire(&mut s, &z, 6, 2, &mut |k, b| {
        lues.push((k, b[0], b[4095]));
        Ok(())
    })
    .unwrap();
    assert_eq!(lues, [(0, 0, 0), (1, 2, 2)]);
    // Au-delà de la dernière page : rien n'est lu ni écrit.
    f.0.borrow_mut().ecritures.clear();
    assert_eq!(garder(&f, &z, &[(z.pages(), 9)]), Err(Motif::Bornes));
    assert_eq!(garder(&f, &z, &[(u64::MAX, 9)]), Err(Motif::Bornes));
    assert_eq!(fichiers::lire(&mut s, &z, z.pages() - 1, 2, &mut |_, _| Ok(())), Err(Motif::Bornes));
    assert_eq!(fichiers::lire(&mut s, &z, u64::MAX, 2, &mut |_, _| Ok(())), Err(Motif::Bornes));
    assert!(f.0.borrow().ecritures.is_empty());
}

#[test]
fn fichiers_refuses() {
    for secteurs in [8, PETITE - 8, PETITE + 1] {
        let f = disque(avec_fichiers(secteurs), Fautes::default());
        assert_eq!(zone(&f), Err(Motif::Partitions));
    }
    let f = disque(avec_fichiers(PETITE), Fautes::default());
    let z = zone(&f).unwrap().unwrap();
    // Écriture perdue par une clé menteuse : la relecture la trouve.
    f.0.borrow_mut().f.oubli = Some(0);
    assert_eq!(garder(&f, &z, &[(3, 5)]), Err(Motif::Relecture));
    // Une clé qui signale un évènement et n'est plus la même n'est plus écrite.
    let mut autre = avec_fichiers(PETITE);
    for l in [1, TOTAL - 1] {
        autre[l * S + 56] ^= 1;
        poser(&mut autre, l * S + 16, &[0; 4]);
        let c = crc32(&autre[l * S..l * S + 92]);
        poser(&mut autre, l * S + 16, &c.to_le_bytes());
    }
    let g = disque(autre, Fautes { lent: 1, ..Default::default() });
    assert_eq!(garder(&g, &z, &[(3, 5)]), Err(Motif::AutreSupport));
    assert!(g.0.borrow().ecritures.is_empty());
    let f = disque(avec_fichiers(PETITE), Fautes { sans_vidage: true, ..Default::default() });
    assert_eq!(garder(&f, &z, &[(3, 5)]), Ok(false));
}
