// SPDX-License-Identifier: MIT
//! Décalages et bits des registres xHCI (§5).

// Capacités (§5.3)
pub const CAPLENGTH: u32 = 0x00;
pub const HCSPARAMS1: u32 = 0x04;
pub const HCSPARAMS2: u32 = 0x08;
pub const HCCPARAMS1: u32 = 0x10;
pub const DBOFF: u32 = 0x14;
pub const RTSOFF: u32 = 0x18;

// Opérationnels (§5.4), relatifs à CAPLENGTH
pub const USBCMD: u32 = 0x00;
pub const USBSTS: u32 = 0x04;
pub const PAGESIZE: u32 = 0x08;
pub const DNCTRL: u32 = 0x14;
pub const CRCR: u32 = 0x18;
pub const DCBAAP: u32 = 0x30;
pub const CONFIG: u32 = 0x38;
pub const PORTSC: u32 = 0x400;

pub const CMD_RS: u32 = 1 << 0;
pub const CMD_HCRST: u32 = 1 << 1;
pub const CMD_INTE: u32 = 1 << 2;

pub const STS_HCH: u32 = 1 << 0;
pub const STS_HSE: u32 = 1 << 2;
pub const STS_EINT: u32 = 1 << 3;
pub const STS_PCD: u32 = 1 << 4;
pub const STS_CNR: u32 = 1 << 11;
pub const STS_HCE: u32 = 1 << 12;

// PORTSC (§5.4.8)
pub const PS_CCS: u32 = 1 << 0;
pub const PS_PED: u32 = 1 << 1;
/// Surintensité en cours.
pub const PS_OCA: u32 = 1 << 3;
pub const PS_PR: u32 = 1 << 4;
pub const PS_PP: u32 = 1 << 9;
pub const PS_CSC: u32 = 1 << 17;
pub const PS_PEC: u32 = 1 << 18;
pub const PS_WRC: u32 = 1 << 19;
pub const PS_OCC: u32 = 1 << 20;
pub const PS_PRC: u32 = 1 << 21;
pub const PS_PLC: u32 = 1 << 22;
pub const PS_CEC: u32 = 1 << 23;
/// Bits d'acquittement (RW1C), hors PED.
pub const PS_CHANGEMENTS: u32 = PS_CSC | PS_PEC | PS_WRC | PS_OCC | PS_PRC | PS_PLC | PS_CEC;
/// Bits à réécrire tels quels pour une écriture « neutre » : lecture seule
/// (CCS, OCA, vitesse, CAS, DR) et lecture-écriture persistants (PLS sans
/// LWS, PP, PIC, WCE/WDE/WOE). Jamais PED (RW1C) ni un bit de changement.
pub const PS_NEUTRE: u32 = 0x0000_0001 | 0x0000_0008 | 0x0000_3c00 | 1 << 24 | 1 << 30 | 0x0000_01e0 | PS_PP | 0x0000_c000 | 0x0e00_0000;

pub fn portsc(port: u8) -> u32 {
    PORTSC + 0x10 * (port as u32 - 1)
}
pub fn vitesse(portsc: u32) -> u8 {
    ((portsc >> 10) & 0xf) as u8
}
pub fn pls(portsc: u32) -> u8 {
    ((portsc >> 5) & 0xf) as u8
}

// Interrupteur 0 (§5.5.2), relatif à RTSOFF
pub const IR0: u32 = 0x20;
pub const IMAN: u32 = 0x00;
pub const IMOD: u32 = 0x04;
pub const ERSTSZ: u32 = 0x08;
pub const ERSTBA: u32 = 0x10;
pub const ERDP: u32 = 0x18;
pub const ERDP_EHB: u64 = 1 << 3;

// Capacités étendues (§7)
pub const XCAP_LEGACY: u8 = 1;
pub const XCAP_PROTOCOLE: u8 = 2;
pub const LEGACY_BIOS: u32 = 1 << 16;
pub const LEGACY_OS: u32 = 1 << 24;

/// Vitesses de port (identifiants PSI par défaut, §7.2.1).
pub const FULL: u8 = 1;
pub const LOW: u8 = 2;
pub const HIGH: u8 = 3;
pub const SUPER: u8 = 4;

pub fn nom_vitesse(v: u8) -> &'static str {
    match v {
        FULL => "FS 12M",
        LOW => "LS 1,5M",
        HIGH => "HS 480M",
        SUPER => "SS 5G",
        5 => "SS+ 10G",
        _ => "?",
    }
}
