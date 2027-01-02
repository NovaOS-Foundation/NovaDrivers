// SPDX-License-Identifier: MIT
//! Échange d'un message CTAP2 avec une clé de sécurité, par rapports HID de 64 octets
//! (CTAPHID, CTAP 2.1 §11.2). Le contenu n'est pas lu ici : il va du service des comptes à
//! la clé, et retour.
//!
//! Automate pur, essayé sur l'hôte. Chaque échange ouvre son propre canal : la fin d'un
//! échange abandonné ne peut pas passer pour une réponse.

pub const PAQUET: usize = 64;
pub const DEMANDE_MAX: usize = 2048;
pub const REPONSE_MAX: usize = 4096;

const DIFFUSION: [u8; 4] = [0xff; 4];
const DEBUT: usize = PAQUET - 7;
const SUITE: usize = PAQUET - 5;
const C_INIT: u8 = 0x86;
const C_CBOR: u8 = 0x90;
const C_ANNULER: u8 = 0x91;
const C_ATTENTE: u8 = 0xbb;
const C_ERREUR: u8 = 0xbf;
/// Aptitude CTAP2 annoncée à l'ouverture d'un canal.
const APTE_CBOR: u8 = 4;

/// Motifs d'échec, donnés au noyau en nombres.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Motif {
    /// La clé est partie ou son endpoint ne répond plus.
    Partie = 1,
    /// Trop long, sans réponse ou sans fin.
    Delai = 2,
    /// Clé ancienne, sans CTAP2.
    SansFido2 = 3,
    /// Trame contraire à la norme.
    Trame = 4,
    /// Erreur CTAPHID rendue par la clé.
    Refus = 5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Suite {
    EnCours,
    /// Octets de la réponse.
    Finie(usize),
    Echec(Motif),
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// Demande d'un canal, à envoyer puis envoyée.
    Ouvrir,
    Canal,
    Envoi,
    Reponse,
    Close,
}

pub struct Echange {
    phase: Phase,
    alea: [u8; 8],
    canal: [u8; 4],
    demande: [u8; DEMANDE_MAX],
    n: usize,
    /// Octets de la demande déjà confiés aux rapports.
    partis: usize,
    reponse: [u8; REPONSE_MAX],
    attendus: usize,
    recus: usize,
    rang: u8,
    annuler: bool,
    code: u8,
}

impl Echange {
    pub const fn neuf() -> Self {
        Self {
            phase: Phase::Close, alea: [0; 8], canal: [0; 4], demande: [0; DEMANDE_MAX], n: 0, partis: 0, reponse: [0; REPONSE_MAX],
            attendus: 0, recus: 0, rang: 0, annuler: false, code: 0,
        }
    }
    /// `alea` distingue cette ouverture de canal d'une autre ; ce n'est pas un secret.
    /// `remplir` pose la demande. Faux si elle est vide ou trop longue.
    pub fn commencer(&mut self, alea: u64, n: usize, remplir: impl FnOnce(&mut [u8]) -> bool) -> bool {
        self.oublier();
        if n == 0 || n > DEMANDE_MAX || !remplir(&mut self.demande[..n]) {
            return false;
        }
        (self.phase, self.alea, self.n, self.partis, self.recus, self.attendus) = (Phase::Ouvrir, alea.to_le_bytes(), n, 0, 0, 0);
        (self.rang, self.annuler, self.code) = (0, false, 0);
        true
    }
    /// Demande et réponse effacées : elles peuvent porter un secret chiffré.
    pub fn oublier(&mut self) {
        self.phase = Phase::Close;
        self.demande.fill(0);
        self.reponse.fill(0);
    }
    pub fn en_cours(&self) -> bool {
        self.phase != Phase::Close
    }
    pub fn reponse(&self) -> &[u8] {
        &self.reponse[..self.recus]
    }
    /// Code CTAPHID du dernier refus, ou zéro.
    pub fn code(&self) -> u8 {
        self.code
    }
    /// La clé répond alors qu'elle abandonne. Sans effet avant l'envoi entier.
    pub fn annuler(&mut self) {
        self.annuler = true;
    }

    /// Prochain rapport à envoyer, un seul à la fois.
    pub fn a_emettre(&mut self) -> Option<[u8; PAQUET]> {
        let mut p = [0; PAQUET];
        match self.phase {
            Phase::Ouvrir => {
                p[..4].copy_from_slice(&DIFFUSION);
                (p[4], p[6]) = (C_INIT, 8);
                p[7..15].copy_from_slice(&self.alea);
                self.phase = Phase::Canal;
            }
            Phase::Envoi => {
                p[..4].copy_from_slice(&self.canal);
                let (tete, place) = if self.partis == 0 {
                    p[4] = C_CBOR;
                    p[5..7].copy_from_slice(&(self.n as u16).to_be_bytes());
                    (7, DEBUT)
                } else {
                    // Au plus 35 rapports pour DEMANDE_MAX : le rang tient sur sept bits.
                    p[4] = ((self.partis - DEBUT) / SUITE) as u8;
                    (5, SUITE)
                };
                let n = place.min(self.n - self.partis);
                p[tete..tete + n].copy_from_slice(&self.demande[self.partis..self.partis + n]);
                self.partis += n;
                if self.partis == self.n {
                    self.phase = Phase::Reponse;
                }
            }
            Phase::Reponse if core::mem::take(&mut self.annuler) => {
                p[..4].copy_from_slice(&self.canal);
                p[4] = C_ANNULER;
            }
            _ => return None,
        }
        Some(p)
    }

    /// Rapport reçu. Celui d'un autre canal est ignoré.
    pub fn recevoir(&mut self, p: &[u8; PAQUET]) -> Suite {
        let s = self.lire(p);
        if matches!(s, Suite::Finie(_) | Suite::Echec(_)) {
            self.phase = Phase::Close;
        }
        s
    }
    fn lire(&mut self, p: &[u8; PAQUET]) -> Suite {
        let n = u16::from_be_bytes([p[5], p[6]]) as usize;
        match self.phase {
            Phase::Canal => {
                if p[..4] != DIFFUSION || p[4] != C_INIT || n < 17 || p[7..15] != self.alea {
                    return Suite::EnCours;
                }
                self.canal.copy_from_slice(&p[15..19]);
                if self.canal == DIFFUSION || self.canal == [0; 4] {
                    return Suite::Echec(Motif::Trame);
                }
                if p[23] & APTE_CBOR == 0 {
                    return Suite::Echec(Motif::SansFido2);
                }
                self.phase = Phase::Envoi;
                Suite::EnCours
            }
            Phase::Envoi | Phase::Reponse if p[..4] == self.canal => {
                if p[4] == C_ERREUR {
                    self.code = p[7];
                    return Suite::Echec(Motif::Refus);
                }
                if self.phase == Phase::Envoi {
                    return Suite::Echec(Motif::Trame);
                }
                if self.attendus == 0 {
                    match p[4] {
                        // La clé travaille, ou attend qu'on la touche : l'écran le demande déjà.
                        C_ATTENTE if n == 1 => return Suite::EnCours,
                        C_CBOR if (1..=REPONSE_MAX).contains(&n) => self.attendus = n,
                        _ => return Suite::Echec(Motif::Trame),
                    }
                    return self.ajouter(&p[7..]);
                }
                if p[4] != self.rang {
                    return Suite::Echec(Motif::Trame);
                }
                self.rang += 1;
                self.ajouter(&p[5..])
            }
            _ => Suite::EnCours,
        }
    }
    fn ajouter(&mut self, b: &[u8]) -> Suite {
        let n = b.len().min(self.attendus - self.recus);
        self.reponse[self.recus..self.recus + n].copy_from_slice(&b[..n]);
        self.recus += n;
        if self.recus == self.attendus { Suite::Finie(self.recus) } else { Suite::EnCours }
    }
}
