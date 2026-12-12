// SPDX-License-Identifier: MIT
//! Sélection du mode commun et propositions Clause 22 pour la page standard.
//! Seul le courtier propriétaire peut exécuter ces commandes après vérification
//! de l'offset, de l'opération et de la valeur.
use super::{
    registres,
    selection::Profil,
    silicium::{Erreur, Lien},
};

// Annonces logiques en duplex intégral, bit de poids faible en premier.
// Le mot de 16 bits appartient au dialogue privé. Une extension des modes
// demande une attribution explicite, jamais une vitesse de remplacement.
const MODES: [u64; 7] = [10, 100, 1_000, 2_500, 5_000, 10_000, 100_000];
pub const CUIVRE: u16 = 0b111;
pub const MULTIDEBIT: u16 = (1 << MODES.len()) - 1;

/// Les capacités viennent du profil admis. Le format d'anneau ne déclare
/// aucune aptitude à négocier les vitesses d'un autre support.
pub fn meilleur(port: u16, support: u16, pair: u16) -> Option<Lien> {
    if (port | support | pair) & !MULTIDEBIT != 0 {
        return None;
    }
    let commun = port & support & pair;
    // Choisir par vitesse. Les futurs bits ne doivent pas renuméroter
    // ceux du protocole pour ajouter un mode intermédiaire.
    let mbits = MODES
        .into_iter()
        .enumerate()
        .filter_map(|(bit, vitesse)| (commun & (1 << bit) != 0).then_some(vitesse))
        .max()?;
    Some(Lien::Actif { mbits, duplex: true })
}

/// Proposition non activante du dialogue privé. Sa validité temporelle et
/// son rattachement au bail sont contrôlés indépendamment par le courtier.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Configuration {
    annonces: [u16; 3],
    mode: Lien,
}

pub fn preparer(port: u16, support: u16, pair: u16, resolu: Lien) -> Option<Configuration> {
    let mode = meilleur(port, support, pair)?;
    (mode == resolu).then_some(Configuration {
        annonces: [port, support, pair],
        mode,
    })
}

impl Configuration {
    pub fn lien(&self) -> Lien {
        self.mode
    }

    /// Une variation même sans changement de vitesse invalide la préparation.
    /// La relecture de configuration est distincte du résultat de négociation.
    pub fn confirmer(
        &self,
        port: u16,
        support: u16,
        pair: u16,
        resolu: Lien,
        relu: Lien,
    ) -> Option<Lien> {
        (self.annonces == [port, support, pair] && self.mode == resolu && self.mode == relu)
            .then_some(self.mode)
    }
}

fn accord_cuivre(local: u16, pair: u16, gb: u16, distant: u16) -> Option<Lien> {
    // Les annonces 10/100 en duplex intégral occupent les bits 6 et 8.
    // Les deux annonces gigabit sont dans des registres différents.
    let modes = |a: u16, gigabit: bool| {
        ((a >> 6) & 1) | ((a >> 7) & 2) | (u16::from(gigabit) << 2)
    };
    let plein = meilleur(
        modes(local, gb & 0x200 != 0),
        CUIVRE,
        modes(pair, distant & 0x800 != 0),
    );
    // Conserver les priorités et les refus propres à la Clause 22.
    if matches!(plein, Some(Lien::Actif { mbits: 1_000, .. })) {
        return plein.filter(|_| distant & 0x3000 == 0x3000);
    }
    if gb & 0x100 != 0 && distant & 0x400 != 0 {
        return None; // 1000 half non pris en charge.
    }
    if matches!(plein, Some(Lien::Actif { mbits: 100, .. })) {
        return plein;
    }
    let commun = local & pair;
    if commun & 0x200 != 0 {
        return None; // T4.
    }
    if commun & 0x80 != 0 {
        return Some(Lien::Actif {
            mbits: 100,
            duplex: false,
        });
    }
    plein.or_else(|| {
        (commun & 0x20 != 0).then_some(Lien::Actif {
            mbits: 10,
            duplex: false,
        })
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LectureAnnonce {
    pub bar: u16,
    pub commandes: [u32; 3],
}

fn adresse(p: Profil) -> u32 {
    match p {
        Profil::I219Tgp => 2, // Page standard du PHY HV.
        Profil::I82574L => 1,
        Profil::AlxB0 => 0, // Le MAC ALX possède son PHY Clause 22 intégré.
    }
}
fn commande(p: Profil, indice: u8, ecriture: Option<u16>) -> u32 {
    let controle = match p {
        // Horloge lente conservée durant le réveil. Utiliser un préambule complet.
        Profil::AlxB0 => 0x0780_0000 | if ecriture.is_none() { 1 << 21 } else { 0 },
        _ => adresse(p) << 21 | if ecriture.is_some() { 1 << 26 } else { 2 << 26 },
    };
    controle | u32::from(indice) << 16 | u32::from(ecriture.unwrap_or(0))
}

pub fn lire_annonce(p: Profil) -> LectureAnnonce {
    LectureAnnonce {
        bar: if p == Profil::AlxB0 { 0x1414 } else { 0x20 },
        commandes: [0, 4, 9].map(|i| commande(p, i, None)),
    }
}

/// Relecture du registre de commande sur la page Clause 22 déjà attribuée.
/// Une réponse encore occupée ne contient pas de donnée utilisable.
pub fn donnee_lue(p: Profil, registre: u8, retour: u32) -> Result<Option<u16>, Erreur> {
    if registre > 31 || retour == u32::MAX {
        return Err(Erreur::Identite);
    }
    let demande = commande(p, registre, None);
    let conforme = match p {
        Profil::AlxB0 => {
            if retour & ((1 << 27) | (1 << 23)) != 0 {
                return Ok(None);
            }
            // Attendre BUSY et START effacés avant d’interpréter les données.
            let champs = (1 << 30) | (7 << 24) | (1 << 22) | (1 << 21) | (31 << 16);
            retour & champs == demande & champs
        }
        Profil::I219Tgp | Profil::I82574L => {
            if retour & (1 << 28) == 0 {
                return Ok(None);
            }
            retour & (1 << 30) == 0 && retour & 0x0fff_0000 == demande
        }
    };
    if conforme {
        Ok(Some(retour as u16))
    } else {
        Err(Erreur::Etat)
    }
}

/// Seule écriture permise : redémarrer l'auto-négociation en préservant
/// l'annonce et les champs BMCR validés, sans reset ni changement de page.
pub fn relancer(p: Profil, bmcr: u16, annonce: u16, gigabit: u16) -> Result<u32, Erreur> {
    let valeur = registres::relancer_negociation(bmcr, annonce, gigabit)?;
    Ok(commande(p, 0, Some(valeur)))
}

/// Dialogue privé. Le courtier garde le port, la page standard et la
/// sérialisation des transactions. Aucune primitive d'écriture du pilote.
pub trait Canal {
    fn lire(&mut self, registre: u8, commande: u32) -> Option<u32>;
    fn statut_mac(&mut self) -> Option<u32>;
}

fn mot(p: Profil, c: &mut impl Canal, r: u8) -> Option<u16> {
    let cmd = commande(p, r, None);
    let v = c.lire(r, cmd)?;
    let d = donnee_lue(p, r, v).ok()??;
    (d != u16::MAX).then_some(d)
}
fn identite(p: Profil, c: &mut impl Canal) -> Option<u32> {
    let id = u32::from(mot(p, c, 2)?) << 16 | u32::from(mot(p, c, 3)?);
    (!matches!(id >> 4, 0 | 0x0fff_ffff)).then_some(id)
}
pub(crate) fn liaison(p: Profil, c: &mut impl Canal, id: u32) -> Option<([u16; 2], u32)> {
    if identite(p, c)? != id {
        return None;
    }
    // BMSR peut mémoriser une coupure. Seule la deuxième lecture décrit
    // le lien courant. Ne pas réutiliser une ancienne résolution de vitesse.
    let b = [mot(p, c, 1)?, mot(p, c, 1)?];
    if super::silicium::faute_distante(b) {
        return None;
    }
    let resolu = if b[1] & 0x24 != 0x24 {
        0
    } else {
        match p {
            Profil::AlxB0 => u32::from(mot(p, c, 17)?),
            Profil::I219Tgp => c.statut_mac()?,
            _ => return None,
        }
    };
    if identite(p, c)? != id {
        return None;
    }
    // Comme dans negocie, conserver la première indication de perte depuis
    // la résolution. Un échantillon de fin absent ou incertain interdit TX.
    if b[1] & 0x24 == 0x24 && mot(p, c, 1)? & 0x34 != 0x24 {
        return None;
    }
    Some((b, resolu))
}
pub(crate) fn cause_lien_alx(c: &mut impl Canal, id: u32) -> Option<()> {
    let p = Profil::AlxB0;
    if identite(p, c)? != id {
        return None;
    }
    let v = mot(p, c, 19)?;
    // Profil limité aux transitions de liaison. Une cause non expliquée
    // ou déjà consommée ne constitue pas un acquittement.
    (v != 0 && v & !0x0c00 == 0 && identite(p, c)? == id).then_some(())
}

/// Profil cuivre initial. L'identité et la page standard restent sous la
/// garde du courtier. Aucune relance ni écriture de registre. Rejeter une
/// résolution MAC/PHY sans mode commun correspondant ou interrompue en cours
/// de lecture. L'échantillon ne garantit pas la persistance du lien.
pub(crate) fn negocie(p: Profil, c: &mut impl Canal, id: u32) -> Option<Lien> {
    struct CanalVerifie<'a, C>(Profil, &'a mut C);
    impl<C: Canal> Mots for CanalVerifie<'_, C> {
        fn lire(&mut self, r: u8) -> Option<u16> {
            mot(self.0, self.1, r)
        }
        fn statut_mac(&mut self) -> Option<u32> {
            self.1.statut_mac()
        }
    }
    interpreter(p, &mut CanalVerifie(p, c), id)
}

// Les sources réelles conservent leurs vérifications de commande et de fin.
// Le profil RAM fournit des mots observés dans l'ordre, sans commande MDIO.
trait Mots {
    fn lire(&mut self, r: u8) -> Option<u16>;
    fn statut_mac(&mut self) -> Option<u32>;
    fn identite(&mut self) -> Option<u32> {
        let id = (u32::from(self.lire(2)?) << 16) | u32::from(self.lire(3)?);
        (!matches!(id >> 4, 0 | 0x0fff_ffff)).then_some(id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Instantane(pub [u32; 13]);

impl Instantane {
    /// Ordre du dialogue de famille. La place 9 contient STATUS pour TGP.
    pub fn interpreter(&self, p: Profil, id: u32) -> Option<Lien> {
        struct Lecteur<'a>(&'a Instantane, usize);
        impl Mots for Lecteur<'_> {
            fn lire(&mut self, r: u8) -> Option<u16> {
                const ORDRE: [u8; 13] = [2, 3, 1, 1, 0, 4, 5, 9, 10, 17, 2, 3, 1];
                (*ORDRE.get(self.1)? == r).then_some(())?;
                let mot = u16::try_from(self.0.0[self.1]).ok()?;
                self.1 += 1;
                (mot != u16::MAX).then_some(mot)
            }
            fn statut_mac(&mut self) -> Option<u32> {
                (self.1 == 9).then_some(())?;
                self.1 += 1;
                Some(self.0.0[9])
            }
        }
        let mut lecteur = Lecteur(self, 0);
        let lien = interpreter(p, &mut lecteur, id)?;
        (lecteur.1 == self.0.len()).then_some(lien)
    }
}

fn interpreter(p: Profil, c: &mut impl Mots, id: u32) -> Option<Lien> {
    if c.identite()? != id {
        return None;
    }
    let b = [c.lire(1)?, c.lire(1)?];
    // Une coupure mémorisée avant la première lecture est possible.
    // Ne jamais ignorer une faute distante, même mémorisée.
    if super::silicium::faute_distante(b) || b[1] & 0x24 != 0x24 {
        return None;
    }
    let bmcr = c.lire(0)?;
    let local = c.lire(4)?;
    let pair = c.lire(5)?;
    let gb = c.lire(9)?;
    let distant = c.lire(10)?;
    // Clause 22. AN actif, ni reset, boucle, veille, isolation, relance,
    // collision forcée, test gigabit ni défaut maître/esclave.
    if bmcr & 0xde80 != 0x1000
        || gb & 0xe000 != 0
        || distant & 0x8000 != 0
        || local & 0x201f != 1
        || pair & 0x601f != 0x4001
    {
        return None;
    }
    let attendu = accord_cuivre(local, pair, gb, distant)?;
    let resolu = match p {
        Profil::AlxB0 => u32::from(c.lire(17)?),
        Profil::I219Tgp => c.statut_mac()?,
        _ => return None,
    };
    let lien = super::silicium::lien(p, b, resolu).ok()?;
    // Une seule lecture finale pour conserver la coupure mémorisée pendant
    // le dialogue. Une seconde lecture pourrait l'effacer.
    if lien != attendu || c.identite()? != id || c.lire(1)? & 0x34 != 0x24 {
        return None;
    }
    Some(lien)
}

#[cfg(test)]
mod tests_negociation {
    use super::*;

    fn plein(mbits: u64) -> Lien {
        Lien::Actif { mbits, duplex: true }
    }

    #[test]
    fn intersection_des_trois_annonces_et_refus_des_bits_inconnus() {
        let vitesses = [
            (64, 100_000), (32, 10_000), (16, 5_000), (8, 2_500),
            (4, 1_000), (2, 100), (1, 10),
        ];
        for port in 0..=127 {
            for support in 0..=127 {
                for pair in 0..=127 {
                    let attendu = vitesses.iter().find_map(|&(bit, debit)| {
                        (port & bit != 0 && support & bit != 0 && pair & bit != 0)
                            .then_some(plein(debit))
                    });
                    assert_eq!(meilleur(port, support, pair), attendu);
                }
            }
        }
        for i in 7..16 {
            let invalide = 1 << i | 7;
            assert_eq!(meilleur(invalide, 7, 7), None);
            assert_eq!(meilleur(7, invalide, 7), None);
            assert_eq!(meilleur(7, 7, invalide), None);
        }
    }

    #[test]
    fn proposition_et_relecture_sans_substitution() {
        let m = plein(1_000);
        let plan = preparer(127, 7, 127, m).unwrap();
        assert_eq!(plan.lien(), m);
        assert_eq!(plan.confirmer(127, 7, 127, m, m), Some(m));
        // La meilleure vitesse reste la même dans les trois cas.
        assert_eq!(plan.confirmer(7, 7, 127, m, m), None);
        assert_eq!(plan.confirmer(127, 6, 127, m, m), None);
        assert_eq!(plan.confirmer(127, 7, 7, m, m), None);
        for autre in [
            Lien::Coupe,
            Lien::Negociation,
            Lien::Actif { mbits: 1_000, duplex: false },
            plein(0), plein(100), plein(2_500), plein(25_000),
        ] {
            assert!(preparer(127, 7, 127, autre).is_none());
            assert_eq!(plan.confirmer(127, 7, 127, autre, m), None);
            assert_eq!(plan.confirmer(127, 7, 127, m, autre), None);
        }
        assert!(preparer(7, 7, 8, plein(2_500)).is_none());
    }

    #[test]
    fn priorites_cuivre_et_resolutions_par_famille() {
        for p in [Profil::I219Tgp, Profil::AlxB0] {
            for (annonce, gigabit, tgp, alx, mbits, duplex) in [
                (0x1e0, 0x3800, 0x83, 0xa800, 1_000, true),
                (0x1e0, 0, 0x43, 0x6800, 100, true),
                (0xe0, 0, 0x42, 0x4800, 100, false),
                (0x60, 0, 0x03, 0x2800, 10, true),
                (0x20, 0, 0x02, 0x0800, 10, false),
            ] {
                let resolu = if p == Profil::I219Tgp { tgp } else { alx };
                let mut lecture = Instantane([
                    0x1234, 0x5670, 0, 0x24, 0x1000, 0x1e1, 0x4001 | annonce,
                    0x200, gigabit, resolu, 0x1234, 0x5670, 0x24,
                ]);
                let id = 0x12345670;
                let mode = Lien::Actif { mbits, duplex };
                assert_eq!(lecture.interpreter(p, id), Some(mode));
                assert!(registres::preparation_mac(p, mode, 0).unwrap().is_some());
                lecture.0[9] = if p == Profil::I219Tgp { 0x82 } else { 0x8800 };
                assert_eq!(lecture.interpreter(p, id), None);
                lecture.0[9] = resolu;
                lecture.0[12] = 0;
                assert_eq!(lecture.interpreter(p, id), None);
            }
        }
        assert_eq!(accord_cuivre(0x100, 0x100, 0x200, 0x800), None);
        assert_eq!(accord_cuivre(0x100, 0x100, 0x100, 0x400), None);
        assert_eq!(accord_cuivre(0x280, 0x280, 0, 0), None);
        for p in [Profil::I219Tgp, Profil::AlxB0, Profil::I82574L] {
            for mbits in [2_500, 5_000, 10_000, 100_000] {
                assert!(registres::preparation_mac(p, plein(mbits), 0).is_err());
                assert!(registres::moteurs(p, plein(mbits), 0).is_err());
            }
        }
    }
}

#[cfg(any(oem_auto_ram, feature = "ethernet-oem-auto-ram", test))]
impl Instantane {
    /// Profil cuivre automatique du banc OEM. L'identité synthétique et
    /// les capacités locales sont figées par famille, jamais par scénario.
    /// La présence de l'annonce du pair ne confère aucun droit d'armement.
    pub fn automatique(&self, p: Profil, id: u32) -> Option<Lien> {
        // Ici l'intervalle de garde inclut la première lecture BMSR.
        // Le contrat historique permet, lui, une coupure plus ancienne.
        (self.0[2] == 0x24).then_some(())?;
        self.resolution_oem(p, id)
    }

    /// Observer un retour éventuel après perte mémorisée. Cette valeur
    /// n'est pas recevable par l'ouverture automatique de ce bail.
    #[cfg(any(feature = "ethernet-oem-auto-ram", all(test, oem_auto_ram)))]
    pub(crate) fn apres_coupure(&self, p: Profil, id: u32) -> Option<Lien> {
        (self.0[2] == 0).then_some(())?;
        self.resolution_oem(p, id)
    }

    fn resolution_oem(&self, p: Profil, id: u32) -> Option<Lien> {
        let attendu = match p {
            Profil::I219Tgp => 0x1234_a5bc,
            Profil::AlxB0 => 0x3456_789b,
            Profil::I82574L => return None,
        };
        let m = &self.0;
        if id != attendu
            || m[3] != 0x24
            || m[12] != 0x24
            || m[4] != 0x1000
            || m[5] != 0x01e1
            || m[7] != 0x0200
            || m[6] & !0x41e1 != 0
            || !matches!(m[8], 0 | 0x3800)
        {
            return None;
        }
        // L'accord Clause 22 vérifie les deux identités et confronte les
        // annonces à STATUS ou PSSR. Si un mode half est prioritaire, le
        // refuser sans inventer une résolution full à vitesse inférieure.
        let lien = self.interpreter(p, id)?;
        match lien {
            Lien::Actif { mbits: 10 | 100 | 1_000, duplex: true } => Some(lien),
            _ => None,
        }
    }
}
