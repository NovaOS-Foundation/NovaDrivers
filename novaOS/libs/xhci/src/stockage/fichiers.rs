// SPDX-License-Identifier: MIT
//! Partition des fichiers de la clé de démarrage, par pages de 4 Kio.
//!
//! Le contenu n'est pas jugé ici : NovaFS le vérifie. La partition est cherchée une
//! fois, à l'ouverture de la clé ; ensuite, aucun accès ne sort de cette étendue.
use super::{Motif, Protocole, SECTEUR, novalogs, scsi::Support};

pub const NOM: &str = "NOVAFICHIERS";
pub const PAGE: usize = 4096;
const SECTEURS: u64 = (PAGE / SECTEUR) as u64;
/// 8 Mio à 256 Mio.
pub const PAGES_MIN: u64 = 2048;
pub const PAGES_MAX: u64 = 65_536;

/// Partition reconnue sur le support de démarrage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Zone {
    lba: u64,
    pages: u64,
    blocs: u64,
    sans_vidage: bool,
}
impl Zone {
    pub fn pages(&self) -> u64 {
        self.pages
    }
    fn lba(&self, page: u64) -> Result<u64, Motif> {
        if page < self.pages { Ok(self.lba + page * SECTEURS) } else { Err(Motif::Bornes) }
    }
}

/// Partition des fichiers du disque `disque`, ou `None` si la clé n'en a pas.
pub fn localiser<P: Protocole>(s: &mut Support<P>, disque: &[u8; 16]) -> Result<Option<Zone>, Motif> {
    let Some(z) = novalogs::trouver(s, disque, NOM)? else { return Ok(None) };
    let pages = z.blocs / SECTEURS;
    if z.blocs % SECTEURS != 0 || !(PAGES_MIN..=PAGES_MAX).contains(&pages) {
        return Err(Motif::Partitions);
    }
    Ok(Some(Zone { lba: z.lba, pages, blocs: s.blocs(), sans_vidage: s.sans_vidage }))
}

/// Reprend le support d'une zone déjà reconnue. S'il signale un évènement, tout est
/// reconnu à nouveau : ce n'est peut-être plus le même.
pub fn reprendre<P: Protocole>(mut p: P, z: &Zone, disque: &[u8; 16]) -> Result<Support<P>, Motif> {
    if Support::pret(&mut p)? {
        return Ok(Support::repris(p, z.blocs, z.sans_vidage));
    }
    let mut s = Support::ouvrir(p)?;
    match localiser(&mut s, disque)? {
        Some(n) if (n.lba, n.pages, n.blocs) == (z.lba, z.pages, z.blocs) => Ok(s),
        _ => Err(Motif::AutreSupport),
    }
}

/// Lit `n` pages à partir de `premiere`, présentées dans l'ordre.
pub fn lire<P: Protocole>(s: &mut Support<P>, z: &Zone, premiere: u64, n: usize, f: &mut dyn FnMut(usize, &[u8; PAGE]) -> Result<(), Motif>) -> Result<(), Motif> {
    let mut b = [0u8; PAGE];
    for k in 0..n {
        s.lire(z.lba(premiere.checked_add(k as u64).ok_or(Motif::Bornes)?)?, &mut b)?;
        f(k, &b)?;
    }
    Ok(())
}

/// Écrit `n` pages, vide le cache du support, puis les relit toutes. `source` donne le
/// numéro et le contenu de la page de rang demandé, à l'identique les deux fois. Rend
/// vrai si le support confirme ses écritures.
pub fn ecrire<P: Protocole>(s: &mut Support<P>, z: &Zone, n: usize, source: &mut dyn FnMut(usize, &mut [u8; PAGE]) -> Result<u64, Motif>) -> Result<bool, Motif> {
    let (mut b, mut relu) = ([0u8; PAGE], [0u8; PAGE]);
    for k in 0..n {
        let page = source(k, &mut b)?;
        s.envoyer(z.lba(page)?, &b)?;
    }
    s.vider()?;
    for k in 0..n {
        let page = source(k, &mut b)?;
        s.lire(z.lba(page)?, &mut relu)?;
        if relu != b {
            return Err(Motif::Relecture);
        }
    }
    Ok(!s.sans_vidage)
}
