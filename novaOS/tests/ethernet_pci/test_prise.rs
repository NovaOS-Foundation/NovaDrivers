// SPDX-License-Identifier: MIT
use ethernet_pci::producteur::{prise::*, *};

struct Banc {
    b: Bail,
    seq: u64,
    valeur: u32,
    preuve: Option<Preuve>,
    commande_heritee: Option<u16>,
    moteur_actif: bool,
    revision_inconnue: bool,
    perte: bool,
    isole: bool,
    bloque: bool,
    muet: bool,
    solde: Option<Solde>,
    ecritures: u32,
}
impl Banc {
    fn neuf(profil: Variante) -> Self {
        Self {
            b: Bail {
                boot: [1, 2],
                ids: [1, 2, 3, 4, 5],
                profil,
                phy: 0x12345001,
                taille: 0x20000,
            },
            seq: 2,
            valeur: if profil == Variante::Alx { 0x502 } else { 0x80 },
            preuve: None,
            commande_heritee: None,
            moteur_actif: false,
            revision_inconnue: false,
            perte: false,
            isole: false,
            bloque: false,
            muet: false,
            solde: Some(Solde {
                consomme: 288,
                produit: 296,
                autres: 0,
            }),
            ecritures: 0,
        }
    }
    fn ouvrir(&mut self) -> Option<(Prise, Suivi, [u8; 37])> {
        let b = self.b;
        Prise::prendre(self, b)
    }
    fn arreter(&mut self) -> (Prise, Suivi) {
        let (p, s, _) = self.ouvrir().unwrap();
        let s = s
            .passage(self, false, 0)
            .unwrap()
            .0
            .passage(self, false, 1)
            .unwrap()
            .0;
        let s = p.engager(self, s).unwrap();
        self.seq += 2;
        let s = s
            .passage(self, true, 0)
            .unwrap()
            .0
            .passage(self, true, 1)
            .unwrap()
            .0;
        (p, s)
    }
}
impl Source for Banc {
    fn courant(&self) -> Option<Bail> {
        Some(self.b)
    }
    fn sequence(&self, b: Bail) -> Option<u64> {
        (b == self.b && !self.isole).then_some(self.seq)
    }
    fn constate(&self, b: Bail, p: Preuve) -> bool {
        self.b == b && self.preuve != Some(p)
    }
    fn commande(&self) -> Option<u16> {
        if self.commande_heritee.is_some() {
            return self.commande_heritee;
        }
        Some(if self.b.profil == Variante::Alx {
            self.valeur as u16
        } else {
            2
        })
    }
    fn registre(&self, o: u32) -> Option<u32> {
        Some(match o {
            0x100 | 0x1480 if self.moteur_actif => 2,
            0xf00 => self.valeur,
            0x5f04 => 4096,
            _ => 0,
        })
    }
    fn identite_phy(&self) -> Option<u32> {
        Some(self.b.phy)
    }
    fn anneaux_pch(&self) -> Option<u16> {
        Some(0)
    }
    fn transition(&self, _: Bail) -> Option<[u32; 2]> {
        Some(if self.b.profil == Variante::Alx {
            [0x502, 0x102]
        } else {
            [0x80, 0xa0]
        })
    }
}
impl Garde for Banc {
    fn pci(&self, _: Bail) -> Option<(u32, u32)> {
        assert!(!self.perte);
        if self.revision_inconnue {
            return Some((0x15fc8086, 0x020000ff));
        }
        Some(if self.b.profil == Variante::Alx {
            (0xe0a11969, 0x02000010)
        } else {
            (0x15fc8086, 0x02000020)
        })
    }
    fn exclusive(&self, b: Bail) -> bool {
        !self.perte && b == self.b
    }
    fn commuter(&mut self, b: Bail, seq: u64, a: u32, z: u32) -> bool {
        assert!(self.exclusive(b) && self.valeur == a && self.seq == seq);
        self.ecritures += 1;
        if !self.muet {
            self.valeur = z
        }
        if !self.bloque {
            self.seq += 2
        }
        true
    }
    fn apres_revocation(&self, _: Bail) -> Option<Solde> {
        self.solde
    }
    fn isoler(&mut self, _: Bail) {
        self.isole = true
    }
}
#[test]
fn prise_et_restitution_exclusives() {
    for v in [Variante::Alx, Variante::Tgp] {
        let mut b = Banc::neuf(v);
        // COMMAND mesurés en 5722 et 5725, toutes les autres preuves
        // favorables sont synthétiques. Aucun droit de fermer le BME hérité.
        b.commande_heritee = Some(if v == Variante::Alx { 7 } else { 6 });
        assert!(b.ouvrir().is_none() && b.isole && b.ecritures == 0);
        let mut b = Banc::neuf(v);
        b.moteur_actif = true;
        assert!(b.ouvrir().is_none() && b.isole && b.ecritures == 0);
        let mut b = Banc::neuf(v);
        b.revision_inconnue = true;
        assert!(b.ouvrir().is_none() && b.isole && b.ecritures == 0);
        let mut b = Banc::neuf(v);
        let original = b.valeur;
        let (p, s) = b.arreter();
        assert_eq!(p.rendre(&mut b, s, [288, 296]), Bilan::RetraitCorrobore);
        assert!(!b.isole && b.valeur == original && b.ecritures == 2);
        for i in 0..9 {
            let mut b = Banc::neuf(v);
            match i {
                0 => b.perte = true,
                1 => b.preuve = Some(Preuve::Domaine),
                2 => b.preuve = Some(Preuve::IrqMasquee),
                3 => b.preuve = Some(Preuve::MsiRemappe),
                4 => b.preuve = Some(Preuve::Drainage),
                5 => b.valeur = if v == Variante::Alx { 2 } else { 32 },
                6 => b.seq = 3,
                7 => b.muet = true,
                _ => b.bloque = true,
            }
            assert!(b.ouvrir().is_none() && b.isole);
            assert_eq!(b.ecritures, u32::from(i >= 7));
        }
        for i in 0..14 {
            let mut b = Banc::neuf(v);
            let (p, s) = b.arreter();
            let mut rx = [288, 296];
            match i {
                0 => b.perte = true,
                1 => b.preuve = Some(Preuve::Invalidations),
                2 => b.preuve = Some(Preuve::Purge),
                3 => b.preuve = Some(Preuve::Drainage),
                4 => b.seq += 2,
                5 => b.b.ids[3] += 1,
                6 => b.solde = None,
                7 => b.solde.as_mut().unwrap().autres = 1,
                8 => rx = [32, 40],
                9 => rx = [296, 288],
                10 => {
                    rx = [0, 256];
                    b.solde = Some(Solde {
                        consomme: 0,
                        produit: 256,
                        autres: 0,
                    })
                }
                11 => b.valeur ^= 64,
                12 => b.muet = true,
                _ => b.bloque = true,
            }
            assert_eq!(p.rendre(&mut b, s, rx), Bilan::Quarantaine);
            assert!(b.isole);
            assert_eq!(b.ecritures, if i >= 12 { 2 } else { 1 });
        }
    }
}

#[test]
fn perte_apres_les_deux_messages_interdit_la_premiere_base() {
    for v in [Variante::Alx, Variante::Tgp] {
        let mut b = Banc::neuf(v);
        let (p, s, _) = b.ouvrir().unwrap();
        let s = s
            .passage(&b, false, 0)
            .unwrap()
            .0
            .passage(&b, false, 1)
            .unwrap()
            .0;
        b.perte = true;
        assert!(p.engager(&mut b, s).is_none() && b.isole && b.ecritures == 1);
    }
}
