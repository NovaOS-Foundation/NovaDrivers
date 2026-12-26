// SPDX-License-Identifier: MIT
//! TRB (§6.4) : construction des commandes et transferts, lecture vérifiée
//! des événements.

pub const NORMAL: u32 = 1;
pub const SETUP: u32 = 2;
pub const DATA: u32 = 3;
pub const STATUS: u32 = 4;
pub const LINK: u32 = 6;
pub const ENABLE_SLOT: u32 = 9;
pub const DISABLE_SLOT: u32 = 10;
pub const ADDRESS_DEVICE: u32 = 11;
pub const CONFIGURE_ENDPOINT: u32 = 12;
pub const EVALUATE_CONTEXT: u32 = 13;
pub const RESET_ENDPOINT: u32 = 14;
pub const STOP_ENDPOINT: u32 = 15;
pub const SET_TR_DEQUEUE: u32 = 16;
pub const NO_OP_CMD: u32 = 23;
pub const EV_TRANSFERT: u32 = 32;
pub const EV_COMMANDE: u32 = 33;
pub const EV_PORT: u32 = 34;
pub const EV_CONTROLEUR: u32 = 37;

// Codes de complétion (§6.4.5)
pub const CC_SUCCES: u8 = 1;
pub const CC_TRANSACTION: u8 = 4;
pub const CC_TRB: u8 = 5;
pub const CC_STALL: u8 = 6;
pub const CC_PAQUET_COURT: u8 = 13;
pub const CC_ETAT_CONTEXTE: u8 = 19;
pub const CC_ARRETE: u8 = 26;
pub const CC_ARRETE_LONGUEUR: u8 = 27;
pub const CC_ARRETE_COURT: u8 = 28;
pub const CC_PLUS_DE_SLOT: u8 = 9;

pub const CYCLE: u32 = 1 << 0;
pub const TC: u32 = 1 << 1;
pub const ISP: u32 = 1 << 2;
pub const IOC: u32 = 1 << 5;
pub const IDT: u32 = 1 << 6;
pub const BSR: u32 = 1 << 9;
pub const DIR_IN: u32 = 1 << 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Trb {
    pub d: [u32; 4],
}

impl Trb {
    pub const fn neuf(ptr: u64, d2: u32, type_: u32, d3: u32) -> Self {
        Self { d: [ptr as u32, (ptr >> 32) as u32, d2, d3 | (type_ << 10)] }
    }
    pub fn type_(&self) -> u32 {
        (self.d[3] >> 10) & 0x3f
    }
    pub fn ptr(&self) -> u64 {
        self.d[0] as u64 | (self.d[1] as u64) << 32
    }
    pub fn cc(&self) -> u8 {
        (self.d[2] >> 24) as u8
    }
    pub fn residu(&self) -> u32 {
        self.d[2] & 0x00ff_ffff
    }
    pub fn slot(&self) -> u8 {
        (self.d[3] >> 24) as u8
    }
    pub fn endpoint(&self) -> u8 {
        ((self.d[3] >> 16) & 0x1f) as u8
    }
    pub fn port(&self) -> u8 {
        (self.d[0] >> 24) as u8
    }
    pub fn cycle(&self) -> bool {
        self.d[3] & CYCLE != 0
    }

    // Commandes (§6.4.3)
    pub const fn no_op() -> Self {
        Self::neuf(0, 0, NO_OP_CMD, 0)
    }
    pub const fn enable_slot() -> Self {
        Self::neuf(0, 0, ENABLE_SLOT, 0)
    }
    pub const fn disable_slot(slot: u8) -> Self {
        Self::neuf(0, 0, DISABLE_SLOT, (slot as u32) << 24)
    }
    pub const fn address_device(entree: u64, slot: u8, bsr: bool) -> Self {
        Self::neuf(entree, 0, ADDRESS_DEVICE, (slot as u32) << 24 | if bsr { BSR } else { 0 })
    }
    pub const fn evaluate_context(entree: u64, slot: u8) -> Self {
        Self::neuf(entree, 0, EVALUATE_CONTEXT, (slot as u32) << 24)
    }
    pub const fn configure_endpoint(entree: u64, slot: u8) -> Self {
        Self::neuf(entree, 0, CONFIGURE_ENDPOINT, (slot as u32) << 24)
    }
    pub const fn reset_endpoint(slot: u8, dci: u8) -> Self {
        Self::neuf(0, 0, RESET_ENDPOINT, (slot as u32) << 24 | (dci as u32) << 16)
    }
    pub const fn stop_endpoint(slot: u8, dci: u8) -> Self {
        Self::neuf(0, 0, STOP_ENDPOINT, (slot as u32) << 24 | (dci as u32) << 16)
    }
    pub const fn set_tr_dequeue(ptr: u64, dcs: bool, slot: u8, dci: u8) -> Self {
        Self::neuf(ptr | dcs as u64, 0, SET_TR_DEQUEUE, (slot as u32) << 24 | (dci as u32) << 16)
    }

    // Transferts de contrôle (§6.4.1.2). trt : 0 sans données, 2 OUT, 3 IN.
    pub fn setup(paquet: [u8; 8], trt: u32) -> Self {
        let a = u32::from_le_bytes([paquet[0], paquet[1], paquet[2], paquet[3]]);
        let b = u32::from_le_bytes([paquet[4], paquet[5], paquet[6], paquet[7]]);
        Self { d: [a, b, 8, IDT | SETUP << 10 | trt << 16] }
    }
    pub const fn data(tampon: u64, longueur: u32, entrant: bool) -> Self {
        Self::neuf(tampon, longueur & 0x1ffff, DATA, ISP | if entrant { DIR_IN } else { 0 })
    }
    /// Transfert Bulk ou Interrupt d'un seul TRB, avis à la fin.
    pub const fn normal(tampon: u64, longueur: u32) -> Self {
        Self::neuf(tampon, longueur & 0x1ffff, NORMAL, ISP | IOC)
    }
    pub const fn status(entrant: bool) -> Self {
        Self::neuf(0, 0, STATUS, IOC | if entrant { DIR_IN } else { 0 })
    }
}

pub fn nom_cc(cc: u8) -> &'static str {
    match cc {
        0 => "invalide",
        1 => "succès",
        2 => "erreur tampon",
        3 => "babble",
        4 => "transaction",
        5 => "TRB",
        6 => "stall",
        7 => "ressource",
        8 => "bande passante",
        9 => "plus de slot",
        11 => "slot non activé",
        12 => "endpoint non activé",
        13 => "paquet court",
        17 => "paramètre",
        19 => "état de contexte",
        21 => "événement perdu",
        24 => "commande abandonnée",
        25 => "commande arrêtée",
        26 => "arrêté",
        27 => "arrêté, longueur",
        _ => "autre",
    }
}
