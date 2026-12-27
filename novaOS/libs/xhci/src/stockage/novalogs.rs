// SPDX-License-Identifier: MIT
//! Recherche en lecture seule d'un emplacement libre de NOVALOGS : table GPT,
//! volume FAT32, puis fichiers préalloués BOOT0001 à BOOT0008.
//!
//! D'après `boot/novalogs` et `kernel/src/journal_usb/reservation.rs` de la
//! v0.26.0, sans allocation. Rien n'est réparé ni créé : la moindre incohérence
//! est un refus.
use super::{Motif, Protocole, SECTEUR, TRANSFERT, scsi::Support};

/// Fichiers et capacités en secteurs, dans l'ordre de dépôt.
pub const FICHIERS: [(&[u8; 11], u64); 5] =
    [(b"RAPPOR~1JSN", 64), (b"JOURNAL TXT", 128), (b"COLLECTEBIN", 2049), (b"MANIFE~1JSN", 4), (b"SHA256~1   ", 1)];
pub const EMPLACEMENTS: usize = 8;
const ENTREES_GPT: usize = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Etendue {
    pub lba: u64,
    pub blocs: u64,
}
impl Etendue {
    pub fn contient(&self, e: &Self) -> bool {
        e.blocs != 0 && e.lba >= self.lba && e.lba.checked_add(e.blocs).is_some_and(|f| f <= self.lba + self.blocs)
    }
    fn touche(&self, e: &Self) -> bool {
        self.lba < e.lba + e.blocs && e.lba < self.lba + self.blocs
    }
}

pub type Zones = [Etendue; FICHIERS.len()];

/// Ce que le support contient d'utile, relu à l'identique après le dépôt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Novalogs {
    /// Identité GPT du disque, propre à une image de démarrage.
    pub disque: [u8; 16],
    pub partition: Etendue,
    pub emplacements: [Option<Zones>; EMPLACEMENTS],
}

struct Crc(u32);
impl Crc {
    fn ajouter(&mut self, b: &[u8]) {
        for &o in b {
            self.0 ^= o as u32;
            for _ in 0..8 {
                self.0 = if self.0 & 1 != 0 { self.0 >> 1 ^ 0xedb8_8320 } else { self.0 >> 1 };
            }
        }
    }
}
pub fn crc32(b: &[u8]) -> u32 {
    let mut c = Crc(!0);
    c.ajouter(b);
    !c.0
}

fn le16(b: &[u8], o: usize) -> u64 {
    u16::from_le_bytes([b[o], b[o + 1]]) as u64
}
fn le32(b: &[u8], o: usize) -> u64 {
    le16(b, o) | le16(b, o + 2) << 16
}
fn le64(b: &[u8], o: usize) -> u64 {
    le32(b, o) | le32(b, o + 4) << 32
}

type Secteur = [u8; SECTEUR];

/// En-tête GPT vérifié : identité, adresse de la table, son CRC, premier et
/// dernier secteurs utilisables, adresse de l'autre en-tête.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Entete {
    disque: [u8; 16],
    table: u64,
    crc: u64,
    utile: (u64, u64),
    autre: u64,
}

fn entete<P: Protocole>(s: &mut Support<P>, ici: u64) -> Result<Entete, Motif> {
    let mut b: Secteur = [0; SECTEUR];
    s.lire(ici, &mut b)?;
    let attendu = le32(&b, 16);
    b[16..20].fill(0);
    let juste = b[..8] == *b"EFI PART"
        && le32(&b, 12) == 92
        && crc32(&b[..92]) as u64 == attendu
        && le64(&b, 24) == ici
        && le32(&b, 80) == ENTREES_GPT as u64
        && le32(&b, 84) == 128;
    let mut disque = [0; 16];
    disque.copy_from_slice(&b[56..72]);
    let e = Entete { disque, table: le64(&b, 72), crc: le32(&b, 88), utile: (le64(&b, 40), le64(&b, 48)), autre: le64(&b, 32) };
    let bornes = e.utile.0 <= e.utile.1 && e.utile.1 < s.blocs() && e.table < s.blocs() && e.autre < s.blocs();
    if juste && bornes { Ok(e) } else { Err(Motif::Partitions) }
}

/// Partition de ce nom, seule à occuper ses secteurs. Absente : `None`.
fn partition<P: Protocole>(s: &mut Support<P>, e: &Entete, nom: &str) -> Result<Option<Etendue>, Motif> {
    let mut voulu = [0u8; 72];
    for (d, c) in voulu.chunks_exact_mut(2).zip(nom.encode_utf16()) {
        d.copy_from_slice(&c.to_le_bytes());
    }
    let mut vues = [Etendue::default(); ENTREES_GPT];
    let mut trouvee = None;
    let mut crc = Crc(!0);
    let mut b: Secteur = [0; SECTEUR];
    for (i, vue) in vues.iter_mut().enumerate() {
        if i % 4 == 0 {
            s.lire(e.table + i as u64 / 4, &mut b)?;
            crc.ajouter(&b);
        }
        let x = &b[i % 4 * 128..][..128];
        if x[..16] == [0; 16] {
            continue;
        }
        let (debut, fin) = (le64(x, 32), le64(x, 40));
        if debut < e.utile.0 || fin < debut || fin > e.utile.1 {
            return Err(Motif::Partitions);
        }
        *vue = Etendue { lba: debut, blocs: fin - debut + 1 };
        if x[56..128] == voulu && trouvee.replace(i).is_some() {
            return Err(Motif::Partitions);
        }
    }
    if !crc.0 as u64 != e.crc {
        return Err(Motif::Partitions);
    }
    let Some(i) = trouvee else { return Ok(None) };
    if vues.iter().enumerate().any(|(j, v)| j != i && v.blocs != 0 && v.touche(&vues[i])) {
        return Err(Motif::Partitions);
    }
    Ok(Some(vues[i]))
}

/// En-tête du support `voulu`, et de lui seul, avec sa copie de fin.
fn table<P: Protocole>(s: &mut Support<P>, voulu: &[u8; 16]) -> Result<Entete, Motif> {
    let e = entete(s, 1)?;
    if e.disque != *voulu || *voulu == [0; 16] {
        return Err(Motif::AutreSupport);
    }
    // La copie de fin doit exister et dire la même chose : un support plus
    // petit que son image, ou qui replie ses adresses, se trahit ici.
    let copie = entete(s, e.autre)?;
    if e.autre <= e.utile.1 || (Entete { table: e.table, autre: e.autre, ..copie }) != e || copie.autre != 1 {
        return Err(Motif::Partitions);
    }
    Ok(e)
}

/// Partition `nom` du support `voulu`, et de lui seul.
pub(super) fn trouver<P: Protocole>(s: &mut Support<P>, voulu: &[u8; 16], nom: &str) -> Result<Option<Etendue>, Motif> {
    let e = table(s, voulu)?;
    partition(s, &e, nom)
}

/// Localise NOVALOGS sur le support `voulu`, et sur lui seul.
pub fn localiser<P: Protocole>(s: &mut Support<P>, voulu: &[u8; 16]) -> Result<Novalogs, Motif> {
    let e = table(s, voulu)?;
    let partition = partition(s, &e, "NOVALOGS")?.ok_or(Motif::SansNovalogs)?;
    let emplacements = Volume::ouvrir(s, partition)?.emplacements(s)?;
    Ok(Novalogs { disque: e.disque, partition, emplacements })
}

struct Volume {
    part: Etendue,
    fat: u64,
    secteurs_fat: u64,
    donnees: u64,
    par_cluster: u64,
    clusters: u64,
    racine: u64,
    /// Dernier secteur de FAT lu.
    cache: (u64, Secteur),
}

impl Volume {
    fn ouvrir<P: Protocole>(s: &mut Support<P>, part: Etendue) -> Result<Self, Motif> {
        let mut b: Secteur = [0; SECTEUR];
        s.lire(part.lba, &mut b)?;
        let (par_cluster, reserves, copies) = (b[13] as u64, le16(&b, 14), b[16] as u64);
        let (total, secteurs_fat, racine) = (le32(&b, 32), le32(&b, 36), le32(&b, 44));
        let donnees = reserves + copies * secteurs_fat;
        let juste = b[510..] == [0x55, 0xaa]
            && b[82..90] == *b"FAT32   "
            && le16(&b, 11) == SECTEUR as u64
            && par_cluster.is_power_of_two()
            && reserves != 0
            && matches!(copies, 1 | 2)
            && secteurs_fat != 0
            && total <= part.blocs
            && donnees < total;
        if !juste {
            return Err(Motif::Volume);
        }
        let clusters = (total - donnees) / par_cluster;
        Ok(Self { part, fat: reserves, secteurs_fat, donnees, par_cluster, clusters, racine, cache: (u64::MAX, [0; SECTEUR]) })
    }

    fn lba(&self, cluster: u64) -> Result<u64, Motif> {
        if cluster < 2 || cluster - 2 >= self.clusters {
            return Err(Motif::Volume);
        }
        Ok(self.part.lba + self.donnees + (cluster - 2) * self.par_cluster)
    }

    fn suivant<P: Protocole>(&mut self, s: &mut Support<P>, cluster: u64) -> Result<Option<u64>, Motif> {
        let (secteur, o) = (cluster * 4 / SECTEUR as u64, cluster as usize * 4 % SECTEUR);
        if secteur >= self.secteurs_fat {
            return Err(Motif::Volume);
        }
        let lba = self.part.lba + self.fat + secteur;
        if self.cache.0 != lba {
            self.cache.0 = u64::MAX;
            s.lire(lba, &mut self.cache.1)?;
            self.cache.0 = lba;
        }
        match le32(&self.cache.1, o) & 0x0fff_ffff {
            0x0fff_fff8.. => Ok(None),
            n => self.lba(n).map(|_| Some(n)),
        }
    }

    /// Étendue d'un fichier dont les clusters se suivent, sans un de plus.
    fn contigu<P: Protocole>(&mut self, s: &mut Support<P>, premier: u64, blocs: u64) -> Result<Etendue, Motif> {
        let n = blocs.div_ceil(self.par_cluster);
        for k in 0..n {
            let voulu = (k + 1 < n).then_some(premier + k + 1);
            if self.suivant(s, premier + k)? != voulu {
                return Err(Motif::Volume);
            }
        }
        let e = Etendue { lba: self.lba(premier)?, blocs };
        if self.part.contient(&e) { Ok(e) } else { Err(Motif::Volume) }
    }

    /// Présente à `f` chaque entrée courte du premier cluster d'un répertoire :
    /// nom, attributs, cluster, taille. macOS et Windows ajoutent les leurs après.
    fn repertoire<P: Protocole>(&self, s: &mut Support<P>, cluster: u64, f: &mut dyn FnMut(&[u8], u8, u64, u64) -> Result<(), Motif>) -> Result<(), Motif> {
        let base = self.lba(cluster)?;
        let mut b: Secteur = [0; SECTEUR];
        for k in 0..self.par_cluster {
            s.lire(base + k, &mut b)?;
            for e in b.chunks_exact(32) {
                match e[0] {
                    0 => return Ok(()),
                    // Effacée, nom long ou nom de volume.
                    0xe5 => {}
                    _ if e[11] & 8 != 0 => {}
                    _ => f(&e[..11], e[11], le16(e, 20) << 16 | le16(e, 26), le32(e, 28))?,
                }
            }
        }
        Ok(())
    }

    fn emplacements<P: Protocole>(&mut self, s: &mut Support<P>) -> Result<[Option<Zones>; EMPLACEMENTS], Motif> {
        let mut dossiers = [0u64; EMPLACEMENTS];
        self.repertoire(s, self.racine, &mut |nom, attr, cluster, _| {
            if attr & 0x10 != 0 && nom[..7] == *b"BOOT000" && matches!(nom[7], b'1'..=b'8') && nom[8..] == *b"   " {
                let d = &mut dossiers[(nom[7] - b'1') as usize];
                if *d != 0 {
                    return Err(Motif::Volume);
                }
                *d = cluster;
            }
            Ok(())
        })?;
        let mut r = [None; EMPLACEMENTS];
        for i in 0..EMPLACEMENTS {
            if dossiers[i] == 0 {
                continue;
            }
            let mut premiers = [0u64; FICHIERS.len()];
            self.repertoire(s, dossiers[i], &mut |nom, attr, cluster, taille| {
                let Some(k) = FICHIERS.iter().position(|f| f.0[..] == *nom) else { return Ok(()) };
                if attr & 0x10 != 0 || taille != FICHIERS[k].1 * SECTEUR as u64 || premiers[k] != 0 {
                    return Err(Motif::Volume);
                }
                premiers[k] = cluster;
                Ok(())
            })?;
            let mut zones = Zones::default();
            for k in 0..FICHIERS.len() {
                zones[k] = self.contigu(s, premiers[k], FICHIERS[k].1)?;
                // Deux fichiers ne partagent aucun secteur, même d'un
                // emplacement à l'autre.
                let deja = r.iter().flatten().flatten().chain(&zones[..k]);
                if deja.into_iter().any(|z: &Etendue| z.touche(&zones[k])) {
                    return Err(Motif::Volume);
                }
            }
            r[i] = Some(zones);
        }
        if r.iter().all(Option::is_none) { Err(Motif::SansNovalogs) } else { Ok(r) }
    }
}

/// Premier emplacement entièrement vierge, numéroté à partir de un. Celui d'un
/// dépôt interrompu garde ses octets et n'est pas repris.
pub fn choisir<P: Protocole>(s: &mut Support<P>, n: &Novalogs) -> Result<(u8, Zones), Motif> {
    let mut b = [0u8; TRANSFERT];
    'suivant: for (i, zones) in n.emplacements.iter().enumerate() {
        let Some(zones) = zones else { continue };
        // Le sceau et le rapport d'abord : un emplacement pris se voit vite.
        for z in zones.iter().rev() {
            let mut k = 0;
            while k < z.blocs {
                let t = &mut b[..((z.blocs - k) as usize * SECTEUR).min(TRANSFERT)];
                s.lire(z.lba + k, t)?;
                if t.iter().any(|&o| o != 0) {
                    continue 'suivant;
                }
                k += (t.len() / SECTEUR) as u64;
            }
        }
        return Ok((i as u8 + 1, *zones));
    }
    Err(Motif::Plein)
}
