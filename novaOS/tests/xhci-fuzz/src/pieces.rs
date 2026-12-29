// SPDX-License-Identifier: MIT
//! Parties essayées seules, beaucoup plus vite que la pile entière.
use crate::disque::{Disque, GUID};
use crate::materiel::{App, Genre, Rep};
use crate::monde::Entree;
use xhci::stockage::depot::{self, Annonce, Source};
use xhci::stockage::scsi::Support;
use xhci::stockage::{Motif, Protocole, Tuyaux, Voie, bot::Bot, comptes, fichiers, uas::Uas};
use xhci::{Erreur, carte, cle, usb};

/// Descripteurs, rapports et trames lus chez un appareil.
pub fn descripteurs(d: &[u8]) {
    let Some((c, d)) = d.split_first() else { return };
    match c % 8 {
        0 => drop(usb::device(d).map(|x| usb::mps0_effectif(&x, c & 8 != 0))),
        1 | 2 => {
            drop(usb::configuration(d));
            let v = c >> 3 & 7;
            if let Some(i) = usb::interfaces(d, v) {
                assert!(i.liste().len() <= usb::MAX_INTERFACES);
                i.carte();
                for x in i.liste() {
                    assert!(x.endpoints().len() <= usb::MAX_ENDPOINTS);
                    x.endpoints().iter().for_each(|e| assert!((2..32).contains(&e.dci())));
                    (x.bot(), x.carte(), x.candidate_cle(), x.triplet());
                }
            }
            if let Some(s) = usb::uas(d, v) {
                s.voies().iter().for_each(|e| assert!((2..32).contains(&e.dci())));
            }
        }
        3 => drop(usb::descripteur_hub(d, c & 8 != 0)),
        4 => drop(usb::rapport_fido(d)),
        5 | 6 => {
            let mut x = cle::Echange::neuf();
            let n = 1 + (*c as usize >> 3) * 60;
            assert!(x.commencer(7, n, |b| {
                b.fill(3);
                true
            }));
            // Le canal est tiré par la clé : la suite du fil est à l'entrée.
            for p in d.chunks(cle::PAQUET) {
                while x.a_emettre().is_some() {}
                let mut r = [0; cle::PAQUET];
                r[..p.len()].copy_from_slice(p);
                if x.recevoir(&r) != cle::Suite::EnCours {
                    break;
                }
            }
            assert!(x.reponse().len() <= cle::REPONSE_MAX);
        }
        _ => {
            let mut x = carte::Echange::neuf();
            assert!(x.commencer(5 + (*c as usize >> 3), |_| true));
            let mut i = 0;
            while i < d.len() {
                let mut m = [0; carte::MESSAGE_MAX];
                x.a_emettre(&mut m);
                let n = (d[i] as usize * 2 + 1).min(d.len() - i);
                if x.recevoir(&d[i..i + n], d[i] & 1 != 0) != cle::Suite::EnCours {
                    break;
                }
                i += n;
            }
            assert!(x.reponse().len() <= carte::REPONSE_MAX);
        }
    }
}

struct Lien {
    e: Entree,
    a: App,
    n: [usize; 4],
    emis: [Option<Result<usize, Erreur>>; 4],
    uas: bool,
    tours: u32,
    /// Données confiées avant leur commande.
    avance: Option<Vec<u8>>,
}
impl Lien {
    fn adresse(&self, v: Voie) -> u8 {
        match (v, self.uas) {
            (Voie::Entree, _) => 0x81,
            (Voie::Sortie, _) => 2,
            (Voie::Commandes, true) => 4,
            (Voie::Etats, true) => 0x83,
            x => panic!("voie {x:?} en BOT"),
        }
    }
    fn tour(&mut self) -> Result<(), Erreur> {
        self.tours += 1;
        if self.tours > 200_000 { Err(Erreur::Deconnecte) } else { Ok(()) }
    }
}
impl Tuyaux for Lien {
    fn recevoir(&mut self, v: Voie, n: usize) -> Result<(), Erreur> {
        self.tour()?;
        assert!(n <= 4096);
        self.n[v as usize] = n;
        Ok(())
    }
    fn emettre(&mut self, v: Voie, b: &[u8]) -> Result<(), Erreur> {
        self.tour()?;
        let adresse = self.adresse(v);
        self.emis[v as usize] = Some(match self.e.octet() {
            c @ 248.. => {
                self.a.menteur = true;
                Err([Erreur::Stall, Erreur::Completion(4), Erreur::Delai("support muet"), Erreur::Deconnecte][c as usize & 3])
            }
            _ if !self.a.pret(adresse) => {
                self.avance = Some(b.to_vec());
                Ok(b.len())
            }
            _ => {
                self.a.recevoir(adresse, b);
                if self.a.pret(2) && let Some(b) = self.avance.take() {
                    self.a.recevoir(2, &b);
                }
                Ok(b.len())
            }
        });
        Ok(())
    }
    fn attendre(&mut self, v: Voie, b: &mut [u8]) -> Result<usize, Erreur> {
        self.tour()?;
        let adresse = self.adresse(v);
        if adresse & 0x80 == 0 {
            return self.emis[v as usize].take().expect("rien d'émis");
        }
        let mut r = match self.a.donner(adresse) {
            None => return Err(Erreur::Delai("support muet")),
            Some(Rep::Erreur(_)) => return Err(Erreur::Stall),
            Some(Rep::Octets(r)) => r,
        };
        let c = self.e.octet();
        if c >= 200 {
            self.a.menteur = true;
        }
        match c {
            200..=239 if !r.is_empty() => for _ in 0..1 + c % 4 {
                let o = (self.e.octet() as usize | (self.e.octet() as usize) << 8) % r.len();
                r[o] = self.e.octet();
            },
            240..=245 => r.truncate(self.e.octet() as usize),
            246..=249 => r = (0..self.e.octet()).map(|_| self.e.octet()).collect(),
            250..=252 => return Err(Erreur::Stall),
            253.. => return Err(Erreur::Completion(4)),
            _ => {}
        }
        let n = self.n[v as usize];
        if r.len() > n {
            return Err(Erreur::Completion(3));
        }
        b[..r.len()].copy_from_slice(&r);
        Ok(r.len())
    }
    fn lever(&mut self, _: Voie) -> Result<(), Erreur> {
        self.tour()
    }
    fn pause_ms(&mut self, _: u32) -> Result<(), Erreur> {
        self.tour()
    }
}

struct Texte(usize);
impl Source for Texte {
    fn longueur(&self) -> usize {
        self.0
    }
    fn lire(&mut self, p: usize, b: &mut [u8]) -> Result<(), Motif> {
        assert!(p < self.0);
        b.fill(b'a' + (p / 512 % 26) as u8);
        Ok(())
    }
}

/// BOT ou UAS, puis tout ce que NovaOS lit et écrit sur la clé de démarrage.
pub fn stockage(d: &[u8]) {
    let mut e = Entree::neuve(d, 0);
    let (c, taches) = (e.octet(), e.octet());
    let (uas, ss) = (c & 1 != 0, c & 2 != 0);
    let disque = Disque { sans_vidage: c & 4 != 0, etranger: c & 0x18 == 0x18, ..Default::default() };
    let l = Lien { e, a: App::support(if ss { 4 } else { 3 }, uas, disque), n: [0; 4], emis: [None; 4], uas, tours: 0, avance: None };
    let l = if uas {
        let mut p = Uas::neuf(l, ss);
        accomplir(&mut p, taches);
        p.tuyaux
    } else {
        let mut p = Bot::neuf(l);
        accomplir(&mut p, taches);
        p.tuyaux
    };
    FAITS.with(|f| {
        let Genre::Support(s) = &l.a.genre else { unreachable!() };
        for (genre, n) in f.borrow_mut().drain(..).filter(|_| !l.a.menteur) {
            if genre == 0 {
                let mut b = vec![0; comptes::EMPLACEMENT];
                Texte(b.len()).lire(0, &mut b[..4096]).unwrap();
                assert!(s.disque.comptes(n)[..4096] == b[..4096], "comptes confirmés mais absents");
            } else {
                assert!(s.disque.page(n).iter().all(|o| *o == n as u8), "page confirmée mais absente");
            }
        }
    });
}
thread_local! { static FAITS: std::cell::RefCell<Vec<(u8, usize)>> = const { std::cell::RefCell::new(vec![]) }; }

fn accomplir(p: &mut impl Protocole, t: u8) {
    FAITS.with(|f| f.borrow_mut().clear());
    if t & 7 == 1 {
        let a = Annonce { disque: GUID, session: [7; 16], version: "0.26.12" };
        let r = Support::ouvrir(&mut *p).and_then(|mut s| depot::deposer(&mut s, &a, &mut Texte(1 + t as usize * 200)));
        assert!(!r.is_ok_and(|d| !(1..=8).contains(&d.emplacement)));
    }
    let r = (|| {
        let mut s = Support::ouvrir(&mut *p)?;
        let f = fichiers::localiser(&mut s, &GUID)?;
        Ok::<_, Motif>((f, comptes::localiser(&mut s, &GUID)?))
    })();
    let Ok((f, c)) = r else { return };
    if let Some(z) = c.filter(|_| t & 2 != 0) {
        let r = comptes::reprendre(&mut *p, &z, &GUID).and_then(|mut s| comptes::ecrire(&mut s, &z, t as usize >> 7, 1, &mut Texte(comptes::EMPLACEMENT)));
        if r.is_ok() {
            FAITS.with(|f| f.borrow_mut().push((0, t as usize >> 7)));
        }
    }
    if let Some(z) = f {
        let n = 1 + (t as usize >> 2) % 16;
        let Ok(mut s) = fichiers::reprendre(&mut *p, &z, &GUID) else { return };
        let r = fichiers::ecrire(&mut s, &z, n, &mut |k, b| {
            b.fill(k as u8 * 3);
            Ok(k as u64 * 3)
        });
        if r.is_ok() {
            FAITS.with(|f| f.borrow_mut().extend((0..n).map(|k| (1, k * 3))));
        }
        let _ = fichiers::lire(&mut s, &z, t.into(), n, &mut |_, _| Ok(()));
    }
}
