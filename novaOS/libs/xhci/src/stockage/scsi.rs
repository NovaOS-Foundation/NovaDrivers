// SPDX-License-Identifier: MIT
//! Commandes SCSI d'un support à accès direct (SPC-4, SBC-3), unité 0 seule.
use super::{Donnees, Issue, Motif, Protocole, SECTEUR, Sense, TRANSFERT};

/// Essais de mise en route, espacés de 100 ms : un disque lent démarre.
const ESSAIS_PRET: u32 = 100;
const ILLEGAL: u8 = 5;
const ATTENTION: u8 = 6;
const PROTEGE: u8 = 7;

pub struct Support<P: Protocole> {
    p: P,
    blocs: u64,
    /// Le support ne connaît pas SYNCHRONIZE CACHE : durée des écritures non
    /// prouvée, à dire à l'utilisateur.
    pub sans_vidage: bool,
}

impl<P: Protocole> Support<P> {
    /// Reconnaît un disque de secteurs de 512 octets. N'écrit rien.
    pub fn ouvrir(p: P) -> Result<Self, Motif> {
        let mut s = Self { p, blocs: 0, sans_vidage: false };
        let mut b = [0u8; 36];
        let r = s.commander(&[0x12, 0, 0, 0, 36, 0], Donnees::Entree(&mut b))?.0;
        // Qualificatif 0 et type 0 : un disque présent.
        if !r.reussie || r.octets < 5 || b[0] != 0 {
            return Err(Motif::PasUnDisque);
        }
        let mut essais = 0;
        while !s.commander(&[0; 6], Donnees::Rien)?.0.reussie {
            essais += 1;
            if essais == ESSAIS_PRET {
                return Err(Motif::JamaisPret);
            }
            s.p.pause_ms(100)?;
        }
        s.blocs = s.capacite()?;
        Ok(s)
    }

    /// Le support répond-il encore, sans rien signaler ?
    pub(super) fn pret(p: &mut P) -> Result<bool, Motif> {
        Ok(p.executer(&[0; 6], Donnees::Rien)?.reussie)
    }
    /// Support déjà reconnu, dont la capacité est connue.
    pub(super) fn repris(p: P, blocs: u64, sans_vidage: bool) -> Self {
        Self { p, blocs, sans_vidage }
    }

    fn capacite(&mut self) -> Result<u64, Motif> {
        let mut c = [0u8; 8];
        let (r, _) = self.commander(&[0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0], Donnees::Entree(&mut c))?;
        if !r.reussie || r.octets != c.len() {
            return Err(Motif::Capacite);
        }
        let mot = |o: usize| u32::from_be_bytes([c[o], c[o + 1], c[o + 2], c[o + 3]]);
        if mot(4) != SECTEUR as u32 {
            return Err(Motif::Secteurs);
        }
        // Tout à un : plus de 2 Tio, hors de portée des commandes à 10 octets.
        match mot(0) {
            0 | u32::MAX => Err(Motif::Capacite),
            dernier => Ok(dernier as u64 + 1),
        }
    }

    pub fn blocs(&self) -> u64 {
        self.blocs
    }
    /// La capacité a-t-elle changé depuis l'ouverture ?
    pub fn stable(&mut self) -> Result<(), Motif> {
        if self.capacite()? == self.blocs { Ok(()) } else { Err(Motif::Capacite) }
    }

    /// Exécute, puis demande la cause d'un échec si le protocole ne l'a pas dite.
    fn commander(&mut self, cdb: &[u8], d: Donnees) -> Result<(Issue, Sense), Motif> {
        let r = self.p.executer(cdb, d)?;
        if r.reussie {
            return Ok((r, [0; 3]));
        }
        if let Some(s) = r.sense {
            return Ok((r, s));
        }
        let mut b = [0u8; 18];
        let s = self.p.executer(&[3, 0, 0, 0, 18, 0], Donnees::Entree(&mut b))?;
        let connu = s.reussie && s.octets >= 14 && b[0] & 0x7e == 0x70;
        Ok((r, if connu { [b[2] & 0xf, b[12], b[13]] } else { [0xff; 3] }))
    }

    fn bloc(&self, op: u8, lba: u64, octets: usize) -> Result<[u8; 10], Motif> {
        let n = (octets / SECTEUR) as u64;
        if octets == 0 || octets > TRANSFERT || octets % SECTEUR != 0 || lba.checked_add(n).is_none_or(|f| f > self.blocs) {
            return Err(Motif::Bornes);
        }
        let l = u32::try_from(lba).map_err(|_| Motif::Bornes)?.to_be_bytes();
        Ok([op, 0, l[0], l[1], l[2], l[3], 0, 0, n as u8, 0])
    }

    pub fn lire(&mut self, lba: u64, b: &mut [u8]) -> Result<(), Motif> {
        let cdb = self.bloc(0x28, lba, b.len())?;
        for reste in [1, 0] {
            b.fill(0);
            let (r, s) = self.commander(&cdb, Donnees::Entree(b))?;
            if r.reussie {
                return if r.octets == b.len() { Ok(()) } else { Err(Motif::Reponse) };
            }
            // Première commande après une remise à zéro : l'avertissement
            // est lu, la lecture se refait sans risque.
            if s[0] != ATTENTION || reste == 0 {
                break;
            }
        }
        Err(Motif::LectureRefusee)
    }

    /// Écrit sans attendre que le support ait vidé son cache. Jamais rejoué.
    pub(super) fn envoyer(&mut self, lba: u64, b: &[u8]) -> Result<(), Motif> {
        let cdb = self.bloc(0x2a, lba, b.len())?;
        let (r, s) = self.commander(&cdb, Donnees::Sortie(b))?;
        match (r.reussie, s[0]) {
            (true, _) if r.octets == b.len() => Ok(()),
            (true, _) => Err(Motif::Reponse),
            (_, PROTEGE) => Err(Motif::Protege),
            _ => Err(Motif::EcritureRefusee),
        }
    }
    fn synchroniser(&mut self, cdb: &[u8; 10]) -> Result<(), Motif> {
        if !self.sans_vidage {
            let (r, s) = self.commander(cdb, Donnees::Rien)?;
            match (r.reussie, s[0]) {
                (true, _) => {}
                (_, ILLEGAL) => self.sans_vidage = true,
                _ => return Err(Motif::EcritureRefusee),
            }
        }
        Ok(())
    }
    /// Vide tout le cache du support (adresse et longueur nulles).
    pub(super) fn vider(&mut self) -> Result<(), Motif> {
        self.synchroniser(&[0x35, 0, 0, 0, 0, 0, 0, 0, 0, 0])
    }

    /// Écrit, vide le cache du support, puis relit et compare. Jamais rejoué.
    /// Réservé au dépôt et aux comptes, qui ont borné l'adresse.
    pub(super) fn ecrire(&mut self, lba: u64, b: &[u8]) -> Result<(), Motif> {
        self.envoyer(lba, b)?;
        let cdb = self.bloc(0x35, lba, b.len())?;
        self.synchroniser(&cdb)?;
        let mut relu = [0u8; TRANSFERT];
        self.lire(lba, &mut relu[..b.len()])?;
        if relu[..b.len()] == *b { Ok(()) } else { Err(Motif::Relecture) }
    }
}
