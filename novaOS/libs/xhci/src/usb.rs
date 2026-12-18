// SPDX-License-Identifier: MIT
//! Requêtes standard USB 2.0 (§9.4) et lecture vérifiée des descripteurs.

pub const GET_DESCRIPTOR: u8 = 6;
pub const SET_CONFIGURATION: u8 = 9;
pub const DESC_DEVICE: u8 = 1;
pub const DESC_CONFIG: u8 = 2;
pub const DESC_INTERFACE: u8 = 4;
pub const DESC_ENDPOINT: u8 = 5;

pub fn get_descriptor(type_: u8, index: u8, longueur: u16) -> [u8; 8] {
    let l = longueur.to_le_bytes();
    [0x80, GET_DESCRIPTOR, index, type_, 0, 0, l[0], l[1]]
}

pub fn set_configuration(valeur: u8) -> [u8; 8] {
    [0x00, SET_CONFIGURATION, valeur, 0, 0, 0, 0, 0]
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub bcd_usb: u16,
    pub classe: u8,
    pub sous_classe: u8,
    pub protocole: u8,
    pub mps0: u8,
    pub vid: u16,
    pub pid: u16,
    pub bcd_device: u16,
    pub nb_configurations: u8,
}

pub fn device(b: &[u8]) -> Option<Device> {
    if b.len() < 18 || b[0] < 18 || b[1] != DESC_DEVICE {
        return None;
    }
    let u = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
    Some(Device {
        bcd_usb: u(2),
        classe: b[4],
        sous_classe: b[5],
        protocole: b[6],
        mps0: b[7],
        vid: u(8),
        pid: u(10),
        bcd_device: u(12),
        nb_configurations: b[17],
    })
}

/// Taille de paquet EP0 effective : en SuperSpeed bMaxPacketSize0 est un
/// exposant (§9.6.1 USB 3.2).
pub fn mps0_effectif(d: &Device, super_: bool) -> Option<u16> {
    if super_ {
        (d.mps0 == 9).then_some(512)
    } else {
        matches!(d.mps0, 8 | 16 | 32 | 64).then_some(d.mps0 as u16)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Configuration {
    pub longueur_totale: u16,
    pub nb_interfaces: u8,
    pub valeur: u8,
    pub attributs: u8,
    pub puissance: u8,
    /// Première interface (alternative 0).
    pub classe_if: u8,
    pub sous_classe_if: u8,
    pub protocole_if: u8,
    pub nb_endpoints: u8,
}

/// Analyse une configuration complète, en vérifiant chaque longueur.
pub fn configuration(b: &[u8]) -> Option<Configuration> {
    if b.len() < 9 || b[0] < 9 || b[1] != DESC_CONFIG {
        return None;
    }
    let total = u16::from_le_bytes([b[2], b[3]]);
    let mut c = Configuration {
        longueur_totale: total,
        nb_interfaces: b[4],
        valeur: b[5],
        attributs: b[7],
        puissance: b[8],
        ..Default::default()
    };
    let fin = (total as usize).min(b.len());
    let mut o = b[0] as usize;
    let mut premiere = true;
    while o + 2 <= fin {
        let l = b[o] as usize;
        if l < 2 || o + l > fin {
            return None;
        }
        if b[o + 1] == DESC_INTERFACE && l >= 9 && premiere && b[o + 3] == 0 {
            c.classe_if = b[o + 5];
            c.sous_classe_if = b[o + 6];
            c.protocole_if = b[o + 7];
            premiere = false;
        }
        if b[o + 1] == DESC_ENDPOINT && l >= 7 {
            c.nb_endpoints += 1;
        }
        o += l;
    }
    Some(c)
}

pub fn nom_classe(c: u8) -> &'static str {
    match c {
        0x01 => "audio",
        0x02 => "communication",
        0x03 => "HID",
        0x07 => "imprimante",
        0x08 => "stockage de masse",
        0x09 => "hub",
        0x0a => "CDC données",
        0x0e => "vidéo",
        0xe0 => "sans fil",
        0xef => "divers",
        0xff => "propriétaire",
        _ => "?",
    }
}
