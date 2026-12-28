// SPDX-License-Identifier: MIT
//! Partition des comptes de la clé de démarrage : deux emplacements de taille
//! fixe, lus ensemble et écrits un par un.
//!
//! Le contenu n'est pas jugé ici : le service des comptes le vérifie. La partition est
//! cherchée une fois, à l'ouverture de la clé ; ensuite, aucun accès ne sort de cette étendue.
use super::depot::Source;
use super::{Motif, Protocole, SECTEUR, TRANSFERT, novalogs, scsi::Support};

pub const NOM: &str = "NOVACOMPTES";
/// Octets d'un emplacement (`novaos_comptes::EMPLACEMENT`).
pub const EMPLACEMENT: usize = 256 * 1024;
const BLOCS: u64 = (EMPLACEMENT / SECTEUR) as u64;
/// Pages d'un emplacement, une par bit du masque d'[`ecrire`].
pub const PAGES: usize = EMPLACEMENT / TRANSFERT;
const _: () = assert!(PAGES == u64::BITS as usize);

/// Partition reconnue sur le support de démarrage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zone {
    lba: u64,
    blocs: u64,
    sans_vidage: bool,
}

/// Partition des comptes du disque `disque`, ou `None` si la clé n'en a pas.
pub fn localiser<P: Protocole>(s: &mut Support<P>, disque: &[u8; 16]) -> Result<Option<Zone>, Motif> {
    match novalogs::trouver(s, disque, NOM)? {
        // Une autre taille n'est pas la partition que NovaOS a préparée.
        Some(z) if z.blocs != 2 * BLOCS => Err(Motif::Partitions),
        z => Ok(z.map(|z| Zone { lba: z.lba, blocs: s.blocs(), sans_vidage: s.sans_vidage })),
    }
}

/// Reprend le support d'une zone déjà reconnue. S'il signale un évènement, tout est
/// reconnu à nouveau : ce n'est peut-être plus le même.
pub fn reprendre<P: Protocole>(mut p: P, z: &Zone, disque: &[u8; 16]) -> Result<Support<P>, Motif> {
    if Support::pret(&mut p)? {
        return Ok(Support::repris(p, z.blocs, z.sans_vidage));
    }
    let mut s = Support::ouvrir(p)?;
    match localiser(&mut s, disque)? {
        Some(n) if (n.lba, n.blocs) == (z.lba, z.blocs) => Ok(s),
        _ => Err(Motif::AutreSupport),
    }
}

/// Présente à `f` la partition entière, dans l'ordre.
pub fn lire<P: Protocole>(s: &mut Support<P>, z: &Zone, f: &mut dyn FnMut(usize, &[u8]) -> Result<(), Motif>) -> Result<(), Motif> {
    let mut b = [0u8; TRANSFERT];
    for p in (0..2 * EMPLACEMENT).step_by(TRANSFERT) {
        s.lire(z.lba + (p / SECTEUR) as u64, &mut b)?;
        f(p, &b)?;
    }
    Ok(())
}

/// Écrit celles des pages `pages` d'un emplacement qui changent, vide le cache du support,
/// puis les relit toutes. `pages` a un bit par page : toutes celles qui diffèrent de ce que
/// la clé porte, et toutes celles qui ne sont pas vides. Rend vrai si le support confirme
/// ses écritures.
///
/// Le registre n'occupe que quelques pages : lire l'emplacement entier faisait attendre à
/// chaque connexion.
pub fn ecrire<P: Protocole>(s: &mut Support<P>, z: &Zone, emplacement: usize, pages: u64, source: &mut dyn Source) -> Result<bool, Motif> {
    if emplacement > 1 || pages == 0 || source.longueur() != EMPLACEMENT {
        return Err(Motif::Bornes);
    }
    let debut = z.lba + emplacement as u64 * BLOCS;
    let (mut b, mut relu) = ([0u8; TRANSFERT], [0u8; TRANSFERT]);
    for ecriture in [true, false] {
        for n in (0..PAGES).filter(|n| pages >> n & 1 != 0) {
            let lba = debut + (n * TRANSFERT / SECTEUR) as u64;
            source.lire(n * TRANSFERT, &mut b)?;
            s.lire(lba, &mut relu)?;
            if relu != b {
                if !ecriture {
                    return Err(Motif::Relecture);
                }
                s.envoyer(lba, &b)?;
            }
        }
        if ecriture {
            s.vider()?;
        }
    }
    s.stable()?;
    Ok(!s.sans_vidage)
}
