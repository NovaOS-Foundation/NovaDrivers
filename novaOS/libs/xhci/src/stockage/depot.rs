// SPDX-License-Identifier: MIT
//! Dépôt du journal de démarrage : seule écriture permise sur un support USB.
//!
//! Même format que `boot/novalogs` (NovaOS/NOVALOGS/2) : cinq fichiers déjà
//! alloués, le sceau SHA-256 en dernier. Chaque bloc est écrit, vidé puis relu ;
//! à la fin, tout est relu et les structures du volume sont comparées à celles
//! du début. Un retrait en cours laisse un emplacement sans sceau, donc non
//! valide, et jamais réécrit.
use super::novalogs::{self, FICHIERS, Novalogs, Zones};
use super::{Motif, Protocole, SECTEUR, TRANSFERT, scsi::Support, sha256::Sha256};

/// Journal du noyau : octets copiés par morceaux, à partir d'une position.
pub trait Source {
    fn longueur(&self) -> usize;
    fn lire(&mut self, position: usize, b: &mut [u8]) -> Result<(), Motif>;
}

pub struct Depot {
    /// Numéro du dossier BOOT.
    pub emplacement: u8,
    /// Faux si le support ne sait pas vider son cache.
    pub durable: bool,
}

pub struct Annonce<'a> {
    /// Identité GPT du support de démarrage, donnée par le chargeur.
    pub disque: [u8; 16],
    /// Aléa du noyau, propre à ce dépôt.
    pub session: [u8; 16],
    pub version: &'a str,
}

/// Collecte PCI vide : le noyau ordinaire n'en fait pas, le format l'exige.
const COLLECTE: [u8; 16] = *b"NVPCID01\x10\0\0\0\0\0\0\0";
const NOMS: [&str; 4] = ["RAPPORT.JSON", "JOURNAL.TXT", "COLLECTE.BIN", "MANIFEST.JSON"];
pub const JOURNAL_MAX: usize = FICHIERS[1].1 as usize * SECTEUR;

struct Texte {
    b: [u8; SECTEUR],
    n: usize,
}
impl core::fmt::Write for Texte {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let d = self.b.get_mut(self.n..self.n + s.len()).ok_or(core::fmt::Error)?;
        d.copy_from_slice(s.as_bytes());
        self.n += s.len();
        Ok(())
    }
}
impl Texte {
    fn composer(a: core::fmt::Arguments) -> Result<Self, Motif> {
        let mut t = Self { b: [0; SECTEUR], n: 0 };
        core::fmt::write(&mut t, a).map_err(|_| Motif::Bornes)?;
        Ok(t)
    }
    fn octets(&self) -> &[u8] {
        &self.b[..self.n]
    }
}

struct Hexa<'a>(&'a [u8]);
impl core::fmt::Display for Hexa<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        self.0.iter().try_for_each(|o| write!(f, "{o:02x}"))
    }
}

struct Fixe<'a>(&'a [u8]);
impl Source for Fixe<'_> {
    fn longueur(&self) -> usize {
        self.0.len()
    }
    fn lire(&mut self, p: usize, b: &mut [u8]) -> Result<(), Motif> {
        b.copy_from_slice(self.0.get(p..p + b.len()).ok_or(Motif::Bornes)?);
        Ok(())
    }
}

/// Emplacement réservé : la seule valeur qui ouvre l'écriture.
struct Reserve<'a, P: Protocole> {
    s: &'a mut Support<P>,
    zones: Zones,
}

impl<P: Protocole> Reserve<'_, P> {
    /// Écrit un fichier entier, complété par `bord`, et rend son empreinte.
    fn fichier(&mut self, k: usize, source: &mut dyn Source, bord: u8) -> Result<[u8; 32], Motif> {
        let z = self.zones[k];
        let n = source.longueur();
        if n == 0 || n > z.blocs as usize * SECTEUR {
            return Err(Motif::Bornes);
        }
        let mut h = Sha256::default();
        let mut b = [0u8; TRANSFERT];
        // Les fichiers texte de taille fixe sont écrits jusqu'au bout.
        let fin = if bord == 0 { n.next_multiple_of(SECTEUR) } else { z.blocs as usize * SECTEUR };
        let mut p = 0;
        while p < fin {
            let t = &mut b[..(fin - p).min(TRANSFERT)];
            t.fill(bord);
            let utile = n.saturating_sub(p).min(t.len());
            source.lire(p, &mut t[..utile])?;
            h.ajouter(&t[..utile]);
            self.s.ecrire(z.lba + (p / SECTEUR) as u64, t)?;
            p += t.len();
        }
        Ok(h.finir())
    }

    fn relire(&mut self, k: usize, n: usize, voulu: &[u8; 32]) -> Result<(), Motif> {
        let z = self.zones[k];
        let mut h = Sha256::default();
        let mut b = [0u8; TRANSFERT];
        let mut p = 0;
        while p < n {
            let utile = (n - p).min(TRANSFERT);
            let t = &mut b[..utile.next_multiple_of(SECTEUR)];
            self.s.lire(z.lba + (p / SECTEUR) as u64, t)?;
            h.ajouter(&t[..utile]);
            p += utile;
        }
        if h.finir() == *voulu { Ok(()) } else { Err(Motif::Relecture) }
    }
}

/// Dépose le journal dans le premier emplacement vierge du support de
/// démarrage. Toute erreur met fin au dépôt, sans reprise.
pub fn deposer<P: Protocole>(s: &mut Support<P>, a: &Annonce, journal: &mut dyn Source) -> Result<Depot, Motif> {
    let longueur = journal.longueur();
    if longueur == 0 || longueur > JOURNAL_MAX || a.session == [0; 16] {
        return Err(Motif::SansJournal);
    }
    let avant: Novalogs = novalogs::localiser(s, &a.disque)?;
    let (emplacement, zones) = novalogs::choisir(s, &avant)?;
    if zones.iter().any(|z| !avant.partition.contient(z)) {
        return Err(Motif::Bornes);
    }
    let session = Hexa(&a.session);
    let rapport = Texte::composer(format_args!(
        "{{\"schema\":\"NovaOS/Diagnostic/2\",\"session\":\"{session}\",\"version_novaos\":\"{}\",\"transport\":\"xhci-ring3\",\"cle_usb\":{{\"blocs\":{}}}}}\n",
        a.version,
        s.blocs()
    ))?;
    let manifeste = Texte::composer(format_args!(
        "{{\"format\":\"NovaOS/NOVALOGS/2\",\"slot\":\"BOOT{emplacement:04}\",\"session\":\"{session}\",\"octets\":{{\"RAPPORT.JSON\":{},\"JOURNAL.TXT\":{longueur},\"COLLECTE.BIN\":{}}}}}\n",
        rapport.n,
        COLLECTE.len()
    ))?;
    let mut r = Reserve { s, zones };
    let h = [
        r.fichier(0, &mut Fixe(rapport.octets()), 0)?,
        r.fichier(1, journal, 0)?,
        r.fichier(2, &mut Fixe(&COLLECTE), 0)?,
        r.fichier(3, &mut Fixe(manifeste.octets()), b' ')?,
    ];
    let sceau = Texte::composer(format_args!(
        "{}  {}\n{}  {}\n{}  {}\n{}  {}\n",
        Hexa(&h[0]), NOMS[0], Hexa(&h[1]), NOMS[1], Hexa(&h[2]), NOMS[2], Hexa(&h[3]), NOMS[3]
    ))?;
    // Relus avant d'être scellés : le sceau n'atteste que ce qui est lisible.
    for (k, n) in [rapport.n, longueur, COLLECTE.len(), manifeste.n].into_iter().enumerate() {
        r.relire(k, n, &h[k])?;
    }
    let hs = r.fichier(4, &mut Fixe(sceau.octets()), b' ')?;
    r.relire(4, sceau.n, &hs)?;
    // Une clé qui replie ses adresses aurait abîmé ses propres tables.
    s.stable()?;
    if novalogs::localiser(s, &a.disque)? != avant {
        return Err(Motif::Relecture);
    }
    Ok(Depot { emplacement, durable: !s.sans_vidage })
}
