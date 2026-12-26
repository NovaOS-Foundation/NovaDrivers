// SPDX-License-Identifier: MIT
//! Code à recopier sur un premier clavier. Sans dépendance : NovaKernel compile
//! ce même fichier pour juger lui-même, sans croire le pilote.

/// Chiffres du code d'épreuve et essais permis.
pub const CHIFFRES: usize = 6;
pub const ESSAIS: u8 = 3;

/// Épreuve du premier clavier : recopier un code tiré au hasard par NovaOS et
/// affiché à l'écran. Un appareil malveillant ne voit pas l'écran. Les chiffres
/// sont reconnus par position physique, donc quelle que soit la disposition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Epreuve {
    code: [u8; CHIFFRES],
    n: usize,
    juste: bool,
    essais: u8,
    avant: [u8; 6],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Etape {
    EnCours,
    /// Code faux, il reste des essais.
    Recommencer,
    Reussie,
    Echouee,
}
impl Epreuve {
    /// `code` : chiffres de 0 à 9 tirés d'un aléa sûr, propre à cette épreuve.
    pub fn neuve(code: [u8; CHIFFRES]) -> Option<Self> {
        code.iter().all(|c| *c < 10).then_some(Self { code, n: 0, juste: true, essais: ESSAIS, avant: [0; 6] })
    }
    /// Chiffres reçus de l'essai en cours, justes ou non.
    pub fn recus(&self) -> u8 {
        self.n as u8
    }
    /// Suit un rapport Boot. Seuls les nouveaux appuis comptent.
    pub fn suivre(&mut self, r: &[u8; 8]) -> Etape {
        let touches = [r[2], r[3], r[4], r[5], r[6], r[7]];
        if touches.contains(&1) {
            return Etape::EnCours; // débordement : trop de touches
        }
        let avant = core::mem::replace(&mut self.avant, touches);
        for (i, t) in touches.iter().enumerate() {
            if avant.contains(t) || touches[..i].contains(t) {
                continue;
            }
            let Some(chiffre) = chiffre(*t) else { continue };
            self.juste &= chiffre == self.code[self.n];
            self.n += 1;
            if self.n < CHIFFRES {
                continue;
            }
            // Le reste du rapport ne compte pas pour l'essai suivant.
            let juste = core::mem::replace(&mut self.juste, true);
            self.n = 0;
            self.essais -= 1;
            return match (juste, self.essais) {
                (true, _) => Etape::Reussie,
                (false, 0) => Etape::Echouee,
                _ => Etape::Recommencer,
            };
        }
        Etape::EnCours
    }
}
/// Usages HID des chiffres : rangée du haut et pavé numérique.
fn chiffre(usage: u8) -> Option<u8> {
    match usage {
        0x1e..=0x27 => Some((usage - 0x1d) % 10),
        0x59..=0x62 => Some((usage - 0x58) % 10),
        _ => None,
    }
}
