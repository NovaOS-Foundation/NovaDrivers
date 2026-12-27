// SPDX-License-Identifier: MIT
//! Partition des comptes de la clé de démarrage : deux emplacements de taille
//! fixe, lus ensemble et écrits un par un.
//!
//! Le contenu n'est pas jugé ici : le service des comptes le vérifie. La
//! partition est cherchée à nouveau avant chaque lecture et chaque écriture.
use super::depot::Source;
use super::novalogs::{self, Etendue};
use super::{Motif, Protocole, SECTEUR, TRANSFERT, scsi::Support};

pub const NOM: &str = "NOVACOMPTES";
/// Octets d'un emplacement (`novaos_comptes::EMPLACEMENT`).
pub const EMPLACEMENT: usize = 256 * 1024;
const BLOCS: u64 = (EMPLACEMENT / SECTEUR) as u64;

fn localiser<P: Protocole>(s: &mut Support<P>, disque: &[u8; 16]) -> Result<Option<Etendue>, Motif> {
    match novalogs::trouver(s, disque, NOM)? {
        // Une autre taille n'est pas la partition que NovaOS a préparée.
        Some(z) if z.blocs != 2 * BLOCS => Err(Motif::Partitions),
        z => Ok(z),
    }
}

/// Présente à `f` la partition entière, dans l'ordre. Faux si la clé n'en a pas.
pub fn lire<P: Protocole>(s: &mut Support<P>, disque: &[u8; 16], f: &mut dyn FnMut(usize, &[u8]) -> Result<(), Motif>) -> Result<bool, Motif> {
    let Some(z) = localiser(s, disque)? else { return Ok(false) };
    let mut b = [0u8; TRANSFERT];
    for p in (0..2 * EMPLACEMENT).step_by(TRANSFERT) {
        s.lire(z.lba + (p / SECTEUR) as u64, &mut b)?;
        f(p, &b)?;
    }
    Ok(true)
}

/// Écrit les blocs qui changent d'un emplacement, puis le relit en entier une fois
/// tout écrit. Rend vrai si le support confirme ses écritures.
///
/// Une clé met bien plus de temps à écrire et à vider un bloc qu'à le lire, et le
/// registre n'en occupe souvent qu'un.
pub fn ecrire<P: Protocole>(s: &mut Support<P>, disque: &[u8; 16], emplacement: usize, source: &mut dyn Source) -> Result<bool, Motif> {
    let z = localiser(s, disque)?.ok_or(Motif::Partitions)?;
    if emplacement > 1 || source.longueur() != EMPLACEMENT {
        return Err(Motif::Bornes);
    }
    let debut = z.lba + emplacement as u64 * BLOCS;
    let (mut b, mut relu) = ([0u8; TRANSFERT], [0u8; TRANSFERT]);
    for ecriture in [true, false] {
        for p in (0..EMPLACEMENT).step_by(TRANSFERT) {
            let lba = debut + (p / SECTEUR) as u64;
            source.lire(p, &mut b)?;
            s.lire(lba, &mut relu)?;
            if relu != b {
                if !ecriture {
                    return Err(Motif::Relecture);
                }
                s.ecrire(lba, &b)?;
            }
        }
    }
    s.stable()?;
    Ok(!s.sans_vidage)
}
