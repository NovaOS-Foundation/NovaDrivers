// SPDX-License-Identifier: MIT
//! Clé de démarrage simulée : GPT, NOVALOGS, NOVACOMPTES et NOVAFICHIERS, puis un disque qui
//! répond aux commandes SCSI. L'image saine est commune ; chaque essai garde ses écritures.
use std::collections::HashMap;
use std::sync::OnceLock;
use xhci::stockage::novalogs::{FICHIERS, crc32};

pub const S: usize = 512;
pub const GUID: [u8; 16] = *b"disque-de-l-essa";
const LOG: usize = 2048;
const LOG_N: usize = 19_000;
const COMPTES: usize = LOG + LOG_N;
const COMPTES_N: usize = 1024;
const FICH: usize = COMPTES + COMPTES_N;
const FICH_N: usize = 2048 * 8;
const TOTAL: usize = FICH + FICH_N + 34;
const RESERVES: usize = 32;
const FAT: usize = ((LOG_N - RESERVES + 2) * 4 + S + 7) / (S + 8);

fn poser(d: &mut [u8], o: usize, b: &[u8]) {
    d[o..o + b.len()].copy_from_slice(b);
}
fn entree(nom: &[u8], attr: u8, cluster: usize, taille: usize) -> [u8; 32] {
    let mut e = [0; 32];
    e[..11].copy_from_slice(nom);
    e[11] = attr;
    e[20..22].copy_from_slice(&((cluster >> 16) as u16).to_le_bytes());
    e[26..28].copy_from_slice(&(cluster as u16).to_le_bytes());
    e[28..].copy_from_slice(&(taille as u32).to_le_bytes());
    e
}
fn fabriquer() -> Vec<u8> {
    let mut d = vec![0u8; TOTAL * S];
    for (i, (nom, debut, n)) in [("NOVALOGS", LOG, LOG_N), ("NOVACOMPTES", COMPTES, COMPTES_N), ("NOVAFICHIERS", FICH, FICH_N)].into_iter().enumerate() {
        let o = 2 * S + 128 * i;
        d[o] = 1 + i as u8;
        poser(&mut d, o + 32, &(debut as u64).to_le_bytes());
        poser(&mut d, o + 40, &((debut + n - 1) as u64).to_le_bytes());
        nom.encode_utf16().enumerate().for_each(|(k, c)| poser(&mut d, o + 56 + 2 * k, &c.to_le_bytes()));
    }
    let table = crc32(&d[2 * S..34 * S]);
    let copie = d[2 * S..34 * S].to_vec();
    poser(&mut d, (TOTAL - 33) * S, &copie);
    for (ici, autre, t) in [(1, TOTAL - 1, 2), (TOTAL - 1, 1, TOTAL - 33)] {
        let mut h = vec![0u8; S];
        poser(&mut h, 0, b"EFI PART\0\0\x01\0\x5c\0\0\0");
        for (o, v) in [(24, ici), (32, autre), (40, 34), (48, TOTAL - 34), (72, t)] {
            poser(&mut h, o, &(v as u64).to_le_bytes());
        }
        poser(&mut h, 56, &GUID);
        for (o, v) in [(80, 128u32), (84, 128), (88, table)] {
            poser(&mut h, o, &v.to_le_bytes());
        }
        let c = crc32(&h[..92]);
        poser(&mut h, 16, &c.to_le_bytes());
        poser(&mut d, ici * S, &h);
    }
    let b = LOG * S;
    for (o, v) in [(11, 512u16), (14, RESERVES as u16), (510, 0xaa55)] {
        poser(&mut d, b + o, &v.to_le_bytes());
    }
    (d[b + 13], d[b + 16]) = (1, 2);
    for (o, v) in [(32, LOG_N), (36, FAT), (44, 2)] {
        poser(&mut d, b + o, &(v as u32).to_le_bytes());
    }
    poser(&mut d, b + 82, b"FAT32   ");
    let mut table = vec![0x0fff_fff8u32, 0x0fff_ffff, 0x0fff_ffff];
    let adresse = |c: usize| (LOG + RESERVES + 2 * FAT + c - 2) * S;
    poser(&mut d, adresse(2), &entree(b"NOVALOGS   ", 8, 0, 0));
    for i in 0..8 {
        let dossier = table.len();
        table.push(0x0fff_ffff);
        poser(&mut d, adresse(2) + 32 * (i + 1), &entree(format!("BOOT000{}   ", i + 1).as_bytes(), 0x10, dossier, 0));
        for (k, (nom, n)) in FICHIERS.into_iter().enumerate() {
            let premier = table.len();
            (1..n as usize).for_each(|j| table.push((premier + j) as u32));
            table.push(0x0fff_ffff);
            poser(&mut d, adresse(dossier) + 32 * k, &entree(nom, 0, premier, n as usize * S));
        }
    }
    for c in 0..2 {
        for (i, v) in table.iter().enumerate() {
            poser(&mut d, (LOG + RESERVES + c * FAT) * S + 4 * i, &v.to_le_bytes());
        }
    }
    d
}
fn image() -> &'static [u8] {
    static I: OnceLock<Vec<u8>> = OnceLock::new();
    I.get_or_init(fabriquer)
}

/// Suite que le disque donne à une commande.
pub enum Suite {
    /// Données à rendre, puis l'état.
    Entree(Vec<u8>),
    /// Octets attendus à cette adresse.
    Sortie(usize, usize),
    Rien,
    Refus([u8; 3]),
}

#[derive(Clone, Default)]
pub struct Disque {
    pub ecrits: HashMap<usize, [u8; S]>,
    /// Pas de SYNCHRONIZE CACHE.
    pub sans_vidage: bool,
    /// Autre disque : son identité diffère de celle du démarrage.
    pub etranger: bool,
    pub sense: [u8; 3],
}
impl Disque {
    fn secteur(&self, lba: usize) -> [u8; S] {
        if let Some(s) = self.ecrits.get(&lba) {
            return *s;
        }
        let mut s = [0; S];
        if let Some(b) = lba.checked_mul(S).and_then(|o| image().get(o..o + S)) {
            s.copy_from_slice(b);
        }
        if self.etranger && lba == 1 {
            s[56] ^= 1;
            s[16..20].fill(0);
            let c = crc32(&s[..92]);
            s[16..20].copy_from_slice(&c.to_le_bytes());
        }
        s
    }
    pub fn commande(&mut self, cdb: &[u8], n: usize) -> Suite {
        let lba = if cdb.len() >= 10 { u32::from_be_bytes(cdb[2..6].try_into().unwrap()) as usize } else { 0 };
        match cdb[0] {
            0 => Suite::Rien,
            0x12 => Suite::Entree(vec![0; 36]),
            3 => {
                let mut s = vec![0; 18];
                (s[0], s[2], s[12], s[13]) = (0x70, self.sense[0], self.sense[1], self.sense[2]);
                Suite::Entree(s)
            }
            0x25 => Suite::Entree([(TOTAL as u32 - 1).to_be_bytes(), 512u32.to_be_bytes()].concat()),
            0x28 => {
                assert_eq!(n, cdb[8] as usize * S, "READ : longueur");
                Suite::Entree((0..n / S).flat_map(|k| self.secteur(lba + k)).collect())
            }
            0x2a => {
                assert_eq!(n, cdb[8] as usize * S, "WRITE : longueur");
                Suite::Sortie(lba, n)
            }
            0x35 if self.sans_vidage => Suite::Refus([5, 0x20, 0]),
            0x35 => Suite::Rien,
            x => panic!("commande SCSI inattendue {x:02x}"),
        }
    }
    /// `honnete` : l'appareil n'a jamais menti. Le pilote sait alors où il écrit.
    pub fn ecrire(&mut self, lba: usize, b: &[u8], honnete: bool) {
        if honnete {
            assert!(!self.etranger, "écriture sur un autre disque que celui du démarrage");
            assert!(lba > LOG + RESERVES + 2 * FAT && lba + b.len() / S <= FICH + FICH_N, "écriture hors des partitions : secteur {lba}");
        }
        for (k, s) in b.chunks_exact(S).enumerate() {
            self.ecrits.insert(lba + k, s.try_into().unwrap());
        }
    }
    pub fn comptes(&self, emplacement: usize) -> Vec<u8> {
        (0..COMPTES_N / 2).flat_map(|k| self.secteur(COMPTES + emplacement * COMPTES_N / 2 + k)).collect()
    }
    pub fn page(&self, n: usize) -> Vec<u8> {
        (0..8).flat_map(|k| self.secteur(FICH + 8 * n + k)).collect()
    }
}
