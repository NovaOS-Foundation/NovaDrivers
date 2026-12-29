// SPDX-License-Identifier: MIT
//! Faux contrôleur xHCI déterministe pour les tests hôte. Il interprète
//! l'anneau de commandes et l'EP0 à chaque doorbell, écrit les contextes de
//! sortie et publie des événements, avec injection de fautes.
#![allow(dead_code)]
use std::collections::VecDeque;
use xhci::trb::{self, Trb};
use xhci::{Dma, Erreur, Materiel};

pub const IOVA0: u64 = 0x4000_0000;
const ARENE: usize = 1 << 22;
const CAPLEN: u32 = 0x40;
const DBOFF: u32 = 0x2000;
const RTSOFF: u32 = 0x3000;
const XECP: u32 = 0x1000;

#[derive(Clone)]
pub struct FauxPeripherique {
    pub vitesse: u8,
    pub device: [u8; 18],
    pub config: Vec<u8>,
    /// Requête (bRequest, wValue>>8) qui répond Stall.
    pub stall: Option<(u8, u8)>,
    /// Prend chaque demande et n'y répond jamais.
    pub muet: bool,
    /// Présent si l'appareil est un hub.
    pub hub: Option<FauxHub>,
    /// Rapports ou blocs à rendre, par adresse d'endpoint IN.
    pub entrees: Vec<(u8, Vec<u8>)>,
    /// Octets reçus sur les endpoints OUT.
    pub recus: Vec<u8>,
    /// Résidu mensonger ajouté aux événements de transfert.
    pub residu_faux: u32,
    /// Réponses à GET_DESCRIPTOR(Configuration) après la première lecture.
    pub config_seconde: Option<Vec<u8>>,
    /// Descripteur de rapport HID.
    pub rapport: Vec<u8>,
}

#[derive(Clone, Default)]
pub struct FauxPort {
    pub etat: u16,
    pub change: u16,
    pub app: Option<Box<FauxPeripherique>>,
}
#[derive(Clone)]
pub struct FauxHub {
    pub ports: Vec<FauxPort>,
    pub autonome: bool,
}

/// Hub à `n` ports, High Speed (vitesse 3), Full Speed (1) ou SuperSpeed (4).
pub fn hub(n: u8, vitesse: u8) -> FauxPeripherique {
    let device = [18, 1, 0x00, 0x02, 9, 0, if vitesse == 3 { 1 } else { 0 }, if vitesse == 4 { 9 } else { 64 }, 0x09, 0x04, 0xaa, 0x55, 0, 1, 1, 2, 3, 1];
    let mut config = vec![9, 2, 25, 0, 1, 1, 0, 0xe0, 0];
    config.extend_from_slice(&[9, 4, 0, 0, 1, 9, 0, 0, 0]);
    config.extend_from_slice(&[7, 5, 0x81, 3, 2, 0, 12]);
    FauxPeripherique {
        vitesse,
        device,
        config,
        hub: Some(FauxHub { ports: vec![FauxPort::default(); n as usize], autonome: true }),
        ..clavier()
    }
}

pub fn clavier() -> FauxPeripherique {
    let device = [18, 1, 0x00, 0x02, 0, 0, 0, 8, 0x27, 0x06, 0x01, 0x00, 0x00, 0x00, 1, 2, 3, 1];
    let mut config = vec![9, 2, 34, 0, 1, 1, 0, 0xa0, 50];
    config.extend_from_slice(&[9, 4, 0, 0, 1, 3, 1, 1, 0]);
    config.extend_from_slice(&[9, 0x21, 0x11, 1, 0, 1, 0x22, 63, 0]);
    config.extend_from_slice(&[7, 5, 0x81, 3, 8, 0, 10]);
    FauxPeripherique { vitesse: 1, device, config, stall: None, muet: false, hub: None, entrees: vec![], recus: vec![], residu_faux: 0, config_seconde: None, rapport: vec![] }
}

/// Page F1D0, usage 1, une entrée et une sortie de 64 octets.
pub const RAPPORT_FIDO: [u8; 34] = [
    0x06, 0xd0, 0xf1, 0x09, 0x01, 0xa1, 0x01, 0x09, 0x20, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x40, 0x81, 0x02, 0x09, 0x21, 0x15, 0x00,
    0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x40, 0x91, 0x02, 0xc0,
];
/// Clé de sécurité composite, comme une YubiKey 5 : clavier, FIDO, carte à puce.
pub fn yubikey() -> FauxPeripherique {
    let mut device = clavier().device;
    (device[7], device[8], device[9], device[10], device[11]) = (64, 0x50, 0x10, 0x07, 0x04);
    let mut c = vec![9, 2, 0, 0, 3, 1, 0, 0x80, 15];
    c.extend([9, 4, 0, 0, 1, 3, 1, 1, 0, 9, 0x21, 0x10, 1, 0, 1, 0x22, 71, 0, 7, 5, 0x81, 3, 8, 0, 10]);
    c.extend([9, 4, 1, 0, 2, 3, 0, 0, 0, 9, 0x21, 0x10, 1, 0, 1, 0x22, 34, 0, 7, 5, 0x04, 3, 64, 0, 2, 7, 5, 0x84, 3, 64, 0, 2]);
    c.extend([9, 4, 2, 0, 3, 0x0b, 0, 0, 0, 54, 0x21]);
    // Commandes courtes et longues (dwFeatures).
    c.extend((0..52).map(|i| if i == 40 { 4 } else { 0 }));
    c.extend([7, 5, 0x02, 2, 64, 0, 0, 7, 5, 0x82, 2, 64, 0, 0, 7, 5, 0x83, 3, 8, 0, 32]);
    c[2] = c.len() as u8;
    FauxPeripherique { device, config: c, rapport: RAPPORT_FIDO.to_vec(), ..clavier() }
}

pub fn stockage() -> FauxPeripherique {
    let device = [18, 1, 0x00, 0x02, 0, 0, 0, 64, 0x46, 0x04, 0x01, 0x00, 0x00, 0x00, 1, 2, 3, 1];
    let mut config = vec![9, 2, 32, 0, 1, 1, 0, 0xc0, 50];
    config.extend_from_slice(&[9, 4, 0, 0, 2, 8, 6, 0x50, 0]);
    config.extend_from_slice(&[7, 5, 0x81, 2, 0, 2, 0]);
    config.extend_from_slice(&[7, 5, 0x02, 2, 0, 2, 0]);
    FauxPeripherique { vitesse: 3, device, config, stall: None, muet: false, hub: None, entrees: vec![], recus: vec![], residu_faux: 0, config_seconde: None, rapport: vec![] }
}

#[derive(Default, Clone, Copy)]
struct SlotFaux {
    actif: bool,
    port: u8,
    sortie: u64,
    deq: u64,
    ccs: bool,
    halte: bool,
    adresse: u8,
    route: u32,
    eps: [Option<EpFaux>; 32],
}
#[derive(Default, Clone, Copy)]
struct EpFaux {
    deq: u64,
    ccs: bool,
}

#[derive(Default)]
pub struct Fautes {
    /// Refuse Disable Slot.
    pub disable_refuse: bool,
    /// Le reset ne se termine jamais (CNR reste levé).
    pub reset_bloque: bool,
    /// Le BIOS détient le contrôleur et le libère après n lectures.
    pub bios: Option<u32>,
    /// Publie un événement de commande hors anneau avant chaque complétion.
    pub evenement_parasite: bool,
    /// Un Stall désigne la première étape du contrôle, comme sous QEMU.
    pub stall_sur_demande: bool,
    /// Ignore les doorbells de commande.
    pub commandes_muettes: bool,
    /// Slot ID rendu par Enable Slot.
    pub slot_force: Option<u8>,
    /// Le contrôleur démarre en marche (R/S = 1).
    pub en_marche: bool,
    /// Scratchpads annoncés.
    pub scratchpad: u32,
    /// Contextes de 64 octets.
    pub csz64: bool,
    /// Pas d'adressage 64 bits.
    pub sans_ac64: bool,
    /// Donne au fournisseur DMA des IOVA au-delà de 4 Gio.
    pub iova_haute: bool,
    /// Tampon DMA franchissant une frontière de 64 Kio.
    pub dma_frontiere: bool,
}

pub struct Faux {
    pub arene: Vec<u8>,
    suivant: usize,
    pub usbcmd: u32,
    pub usbsts: u32,
    pub config: u32,
    pub dcbaap: u64,
    crcr: u64,
    cmd_deq: u64,
    cmd_ccs: bool,
    erstba: u64,
    erstsz: u32,
    pub erdp: u64,
    ev_idx: usize,
    ev_cycle: bool,
    pub portsc: [u32; 8],
    pub peripheriques: [Option<FauxPeripherique>; 8],
    slots: [SlotFaux; 33],
    pub fautes: Fautes,
    legacy: u32,
    lectures_legacy: u32,
    pub temps_us: u64,
    pub journal: Vec<String>,
    pub file: VecDeque<Trb>,
    pub scratch_vus: usize,
}

impl Faux {
    pub fn neuf(fautes: Fautes) -> Self {
        let mut f = Faux {
            arene: vec![0; ARENE],
            suivant: 0,
            usbcmd: 0,
            usbsts: 1,
            config: 0,
            dcbaap: 0,
            crcr: 0,
            cmd_deq: 0,
            cmd_ccs: true,
            erstba: 0,
            erstsz: 0,
            erdp: 0,
            ev_idx: 0,
            ev_cycle: true,
            portsc: [0x2a0; 8],
            peripheriques: Default::default(),
            slots: [SlotFaux::default(); 33],
            legacy: 0,
            lectures_legacy: 0,
            temps_us: 0,
            journal: vec![],
            file: VecDeque::new(),
            scratch_vus: 0,
            fautes,
        };
        if f.fautes.en_marche {
            f.usbcmd = 1;
            f.usbsts = 0;
        }
        if f.fautes.bios.is_some() {
            f.legacy = 1 << 16;
        }
        f
    }

    /// Branche un périphérique : ports 1–4 USB2, 5–8 USB3.
    pub fn brancher(&mut self, port: u8, p: FauxPeripherique) {
        let i = port as usize - 1;
        let usb3 = port >= 5;
        let mut v = 0x200 | 1 | 1 << 17 | (p.vitesse as u32) << 10;
        if usb3 {
            v |= 2; // PED : liaison établie
        }
        self.portsc[i] = v;
        self.peripheriques[i] = Some(p);
        self.evenement(Trb::neuf(0, 1 << 24, trb::EV_PORT, 0).avec_port(port));
    }

    /// Débranche l'appareil d'un port racine.
    pub fn debrancher(&mut self, port: u8) {
        let i = port as usize - 1;
        self.portsc[i] = 0x2a0 | 1 << 17;
        self.peripheriques[i] = None;
        self.evenement(Trb::neuf(0, 1 << 24, trb::EV_PORT, 0).avec_port(port));
    }

    /// Appareil au bout d'une route, depuis un port racine.
    pub fn app(&mut self, port: u8, route: u32) -> Option<&mut FauxPeripherique> {
        let mut d = self.peripheriques.get_mut(port as usize - 1)?.as_mut()?;
        let mut r = route;
        while r != 0 {
            d = d.hub.as_mut()?.ports.get_mut((r & 0xf) as usize - 1)?.app.as_mut()?;
            r >>= 4;
        }
        Some(d)
    }

    /// Branche (ou retire) un appareil sur un port de hub, puis signale le
    /// changement par l'endpoint Interrupt du hub.
    pub fn sur_hub(&mut self, port: u8, route: u32, n: u8, a: Option<FauxPeripherique>) {
        let h = self.app(port, route).expect("hub");
        let ss = h.vitesse == 4;
        let p = &mut h.hub.as_mut().expect("hub").ports[n as usize - 1];
        p.etat = match &a {
            None => 0x100,
            Some(_) if ss => 0x203,
            Some(x) => 0x101 | match x.vitesse { 3 => 1 << 10, 2 => 1 << 9, _ => 0 },
        };
        p.change |= 1;
        p.app = a.map(Box::new);
        h.entrees.push((0x81, (1u16 << n).to_le_bytes().to_vec()));
        self.servir();
    }

    /// Donne un rapport ou un bloc à un endpoint IN.
    pub fn donner(&mut self, port: u8, route: u32, adresse: u8, b: &[u8]) {
        self.app(port, route).expect("appareil").entrees.push((adresse, b.to_vec()));
        self.servir();
    }

    fn servir(&mut self) {
        for s in 1..=32u8 {
            for dci in 2..32u8 {
                if self.slots[s as usize].eps[dci as usize].is_some() {
                    self.ep(s, dci);
                }
            }
        }
    }

    fn etat_ep(&mut self, s: u8, dci: u8, e: Option<u32>) -> u32 {
        let o = self.slots[s as usize].sortie + self.ctx() * dci as u64;
        let d0 = self.l32(o);
        if let Some(e) = e {
            self.e32(o, (d0 & !7) | e);
        }
        d0 & 7
    }

    /// Exécute les TRB publiés d'un endpoint Bulk ou Interrupt.
    fn ep(&mut self, s: u8, dci: u8) {
        for _ in 0..512 {
            let sl = self.slots[s as usize];
            let Some(e) = sl.eps[dci as usize] else { panic!("doorbell sur un endpoint fermé") };
            if self.etat_ep(s, dci, None) != 1 {
                return;
            }
            let t = self.lire_trb(e.deq);
            if t.cycle() != e.ccs {
                return;
            }
            if t.type_() == trb::LINK {
                self.slots[s as usize].eps[dci as usize] = Some(EpFaux { deq: t.ptr(), ccs: e.ccs ^ (t.d[3] & trb::TC != 0) });
                continue;
            }
            assert_eq!(t.type_(), trb::NORMAL);
            let l = t.d[2] & 0x1ffff;
            let adresse = dci >> 1 | (dci & 1) << 7;
            let o = self.p(t.ptr());
            let Some(a) = self.app(sl.port, sl.route) else { return };
            let menti = a.residu_faux;
            let (cc, res) = if dci & 1 == 1 {
                let Some(i) = a.entrees.iter().position(|x| x.0 == adresse) else { return };
                let b = a.entrees.remove(i).1;
                if b.is_empty() {
                    (6, l) // bloc vide : l'appareil répond Stall
                } else {
                    let n = b.len().min(l as usize);
                    self.arene[o..o + n].copy_from_slice(&b[..n]);
                    (if n < l as usize { 13 } else { 1 }, l - n as u32)
                }
            } else {
                let b = self.arene[o..o + l as usize].to_vec();
                self.app(sl.port, sl.route).unwrap().recus.extend(b);
                (1, 0)
            };
            self.slots[s as usize].eps[dci as usize] = Some(EpFaux { deq: e.deq + 16, ccs: e.ccs });
            if cc == 6 {
                self.etat_ep(s, dci, Some(2));
            }
            self.evenement(Trb::neuf(e.deq, (cc as u32) << 24 | (res + menti), trb::EV_TRANSFERT, (s as u32) << 24 | (dci as u32) << 16));
        }
    }

    fn p(&self, iova: u64) -> usize {
        assert!(iova >= IOVA0 && ((iova - IOVA0) as usize) < ARENE, "IOVA hors arène : {iova:#x}");
        (iova - IOVA0) as usize
    }
    pub fn l32(&self, iova: u64) -> u32 {
        let o = self.p(iova);
        u32::from_le_bytes(self.arene[o..o + 4].try_into().unwrap())
    }
    pub fn e32(&mut self, iova: u64, v: u32) {
        let o = self.p(iova);
        self.arene[o..o + 4].copy_from_slice(&v.to_le_bytes());
    }
    pub fn l64(&self, iova: u64) -> u64 {
        self.l32(iova) as u64 | (self.l32(iova + 4) as u64) << 32
    }
    fn lire_trb(&self, iova: u64) -> Trb {
        Trb { d: [self.l32(iova), self.l32(iova + 4), self.l32(iova + 8), self.l32(iova + 12)] }
    }
    fn ctx(&self) -> u64 {
        if self.fautes.csz64 { 64 } else { 32 }
    }

    pub fn evenement(&mut self, t: Trb) {
        if self.erstsz == 0 || self.usbcmd & 1 == 0 {
            self.file.push_back(t);
            return;
        }
        let base = self.l64(self.erstba);
        let n = self.l32(self.erstba + 8) as usize;
        let a = base + (self.ev_idx * 16) as u64;
        let d3 = (t.d[3] & !1) | self.ev_cycle as u32;
        self.e32(a, t.d[0]);
        self.e32(a + 4, t.d[1]);
        self.e32(a + 8, t.d[2]);
        self.e32(a + 12, d3);
        self.ev_idx += 1;
        if self.ev_idx == n {
            self.ev_idx = 0;
            self.ev_cycle = !self.ev_cycle;
        }
        self.usbsts |= 1 << 3;
    }

    fn completion(&mut self, ptr: u64, cc: u8, slot: u8) {
        if self.fautes.evenement_parasite {
            self.evenement(Trb::neuf(IOVA0 + ARENE as u64 - 16, 1 << 24, trb::EV_COMMANDE, 0));
            self.evenement(Trb::neuf(0x1234_5670, 1 << 24, trb::EV_TRANSFERT, 1 << 24 | 1 << 16));
        }
        self.evenement(Trb::neuf(ptr, (cc as u32) << 24, trb::EV_COMMANDE, (slot as u32) << 24));
    }

    fn sortie(&self, slot: u8) -> u64 {
        self.l64(self.dcbaap + slot as u64 * 8)
    }

    fn executer_commandes(&mut self) {
        if self.fautes.commandes_muettes {
            return;
        }
        for _ in 0..512 {
            let t = self.lire_trb(self.cmd_deq);
            if t.cycle() != self.cmd_ccs {
                return;
            }
            let ici = self.cmd_deq;
            if t.type_() == trb::LINK {
                self.cmd_deq = t.ptr();
                if t.d[3] & trb::TC != 0 {
                    self.cmd_ccs = !self.cmd_ccs;
                }
                continue;
            }
            self.cmd_deq += 16;
            self.journal.push(format!("commande {}", t.type_()));
            self.commande(ici, t);
        }
        panic!("anneau de commandes sans fin");
    }

    fn commande(&mut self, ici: u64, t: Trb) {
        let c = self.ctx();
        match t.type_() {
            trb::NO_OP_CMD => self.completion(ici, 1, 0),
            trb::ENABLE_SLOT => {
                let s = self.fautes.slot_force.unwrap_or_else(|| (1..=32).find(|&i| !self.slots[i as usize].actif).unwrap_or(0));
                if s == 0 {
                    return self.completion(ici, 9, 0);
                }
                if (s as usize) < self.slots.len() {
                    self.slots[s as usize].actif = true;
                }
                self.completion(ici, 1, s)
            }
            trb::DISABLE_SLOT => {
                let s = t.slot();
                let ok = (s as usize) < self.slots.len() && self.slots[s as usize].actif && !self.fautes.disable_refuse;
                if ok {
                    self.slots[s as usize] = SlotFaux::default();
                }
                self.completion(ici, if ok { 1 } else { 11 }, s)
            }
            trb::ADDRESS_DEVICE => {
                let s = t.slot();
                let e = t.ptr();
                let add = self.l32(e + 4);
                let s0 = self.l32(e + c);
                let s1 = self.l32(e + c + 4);
                let ep1 = self.l32(e + 2 * c + 4);
                let deq = self.l64(e + 2 * c + 8);
                let port = (s1 >> 16) as u8;
                if add != 0b11 || s0 >> 27 != 1 || (ep1 >> 3) & 7 != 4 || (ep1 >> 1) & 3 != 3 || deq & 1 == 0 {
                    return self.completion(ici, 17, s);
                }
                let route = s0 & 0xf_ffff;
                if port == 0 || port > 8 || self.app(port, route).is_none() {
                    return self.completion(ici, 4, s);
                }
                let out = self.sortie(s);
                let sl = &mut self.slots[s as usize];
                sl.port = port;
                sl.sortie = out;
                sl.deq = deq & !0xf;
                sl.ccs = true;
                sl.adresse = s;
                sl.route = route;
                for k in (0..c).step_by(4) {
                    let v = self.l32(e + c + k);
                    self.e32(out + k, v);
                }
                for k in (0..c).step_by(4) {
                    let v = self.l32(e + 2 * c + k);
                    self.e32(out + c + k, v);
                }
                self.e32(out + 12, 2 << 27 | s as u32);
                let d0 = self.l32(out + c);
                self.e32(out + c, (d0 & !7) | 1);
                self.completion(ici, 1, s)
            }
            trb::EVALUATE_CONTEXT => {
                let s = t.slot();
                let e = t.ptr();
                if self.l32(e + 4) != 0b10 {
                    return self.completion(ici, 17, s);
                }
                let out = self.slots[s as usize].sortie;
                let mps = self.l32(e + 2 * c + 4) & 0xffff_0000;
                let d1 = self.l32(out + c + 4);
                self.e32(out + c + 4, (d1 & 0xffff) | mps);
                self.journal.push(format!("mps0 {}", mps >> 16));
                self.completion(ici, 1, s)
            }
            trb::CONFIGURE_ENDPOINT => {
                let s = t.slot();
                let e = t.ptr();
                if self.l32(e) & 3 != 0 || self.l32(e + 4) & 3 != 1 {
                    return self.completion(ici, 5, s);
                }
                let out = self.slots[s as usize].sortie;
                let add = self.l32(e + 4);
                let s0 = self.l32(e + c);
                assert_eq!(self.l32(e), 0, "aucun endpoint retiré");
                for dci in 2..32u64 {
                    if add & 1 << dci != 0 {
                        assert!(s0 >> 27 >= dci as u32, "Context Entries trop petit");
                        let i = e + (dci + 1) * c;
                        let d1 = self.l32(i + 4);
                        assert!(d1 >> 16 != 0 && (d1 >> 3) & 3 != 0 && (d1 >> 5) & 1 == dci as u32 & 1, "contexte d'endpoint");
                        let deq = self.l64(i + 8);
                        self.slots[s as usize].eps[dci as usize] = Some(EpFaux { deq: deq & !0xf, ccs: deq & 1 != 0 });
                        for k in (0..c).step_by(4) {
                            let v = self.l32(i + k);
                            self.e32(out + dci * c + k, v);
                        }
                        self.etat_ep(s, dci as u8, Some(1));
                    }
                }
                if s0 >> 26 & 1 != 0 {
                    self.journal.push(format!("hub slot {s} ports {}", self.l32(e + c + 4) >> 24));
                }
                for k in [0, 4, 8] {
                    let v = self.l32(e + c + k);
                    self.e32(out + k, v);
                }
                let d3 = self.l32(out + 12);
                self.e32(out + 12, (d3 & 0x07ff_ffff) | 3 << 27);
                self.completion(ici, 1, s)
            }
            trb::RESET_ENDPOINT | trb::STOP_ENDPOINT | trb::SET_TR_DEQUEUE if t.endpoint() != 1 => {
                let (s, dci) = (t.slot(), t.endpoint());
                let etat = self.etat_ep(s, dci, None);
                let ok = match t.type_() {
                    trb::RESET_ENDPOINT => etat == 2,
                    trb::STOP_ENDPOINT => etat == 1,
                    _ => etat == 3,
                };
                if ok {
                    let suite = if t.type_() == trb::SET_TR_DEQUEUE { 1 } else { 3 };
                    self.etat_ep(s, dci, Some(suite));
                    let e = self.slots[s as usize].eps[dci as usize].expect("endpoint");
                    if t.type_() == trb::SET_TR_DEQUEUE {
                        self.slots[s as usize].eps[dci as usize] = Some(EpFaux { deq: t.ptr() & !0xf, ccs: t.ptr() & 1 != 0 });
                    } else if t.type_() == trb::STOP_ENDPOINT {
                        let x = self.lire_trb(e.deq);
                        if x.cycle() == e.ccs && x.type_() == trb::NORMAL {
                            let l = x.d[2] & 0x1ffff;
                            self.evenement(Trb::neuf(e.deq, 26 << 24 | l, trb::EV_TRANSFERT, (s as u32) << 24 | (dci as u32) << 16));
                        }
                    }
                }
                self.completion(ici, if ok { 1 } else { 19 }, s)
            }
            trb::RESET_ENDPOINT => {
                let s = t.slot();
                let sl = &mut self.slots[s as usize];
                let ok = sl.halte;
                sl.halte = false;
                let out = sl.sortie;
                if ok {
                    let d0 = self.l32(out + c);
                    self.e32(out + c, (d0 & !7) | 3);
                }
                self.completion(ici, if ok { 1 } else { 19 }, s)
            }
            trb::STOP_ENDPOINT => {
                let s = t.slot();
                let out = self.slots[s as usize].sortie;
                let d0 = self.l32(out + c);
                self.e32(out + c, (d0 & !7) | 3);
                self.completion(ici, 1, s)
            }
            trb::SET_TR_DEQUEUE => {
                let s = t.slot();
                let sl = &mut self.slots[s as usize];
                sl.deq = t.ptr() & !0xf;
                sl.ccs = t.ptr() & 1 != 0;
                let out = sl.sortie;
                let d0 = self.l32(out + c);
                self.e32(out + c, (d0 & !7) | 1);
                self.completion(ici, 1, s)
            }
            x => panic!("commande inattendue {x}"),
        }
    }

    fn ep0(&mut self, s: u8) {
        if self.slots[s as usize].halte {
            return;
        }
        let mut setup: Option<[u8; 8]> = None;
        let mut donnees: Option<(u64, u64, u32, bool)> = None;
        for _ in 0..64 {
            let sl = self.slots[s as usize];
            let t = self.lire_trb(sl.deq);
            if t.cycle() != sl.ccs {
                return;
            }
            let ici = sl.deq;
            if t.type_() == trb::LINK {
                self.slots[s as usize].deq = t.ptr();
                if t.d[3] & trb::TC != 0 {
                    self.slots[s as usize].ccs = !sl.ccs;
                }
                continue;
            }
            self.slots[s as usize].deq += 16;
            match t.type_() {
                trb::SETUP => {
                    assert!(t.d[3] & trb::IDT != 0 && t.d[2] & 0x1ffff == 8, "Setup TRB mal formé");
                    let mut p = [0u8; 8];
                    p[..4].copy_from_slice(&t.d[0].to_le_bytes());
                    p[4..].copy_from_slice(&t.d[1].to_le_bytes());
                    setup = Some(p);
                }
                trb::DATA => donnees = Some((ici, t.ptr(), t.d[2] & 0x1ffff, t.d[3] & trb::ISP != 0)),
                trb::STATUS => {
                    let p = setup.take().expect("Status sans Setup");
                    let (port, route) = (self.slots[s as usize].port, self.slots[s as usize].route);
                    if self.app(port, route).is_some_and(|a| a.muet) {
                        return;
                    }
                    if self.repondre(s, p, donnees.take(), ici) {
                        return;
                    }
                }
                x => panic!("TRB {x} sur l'EP0"),
            }
        }
    }

    /// Exécute une requête de contrôle ; vrai si l'endpoint s'est arrêté.
    fn repondre(&mut self, s: u8, p: [u8; 8], d: Option<(u64, u64, u32, bool)>, statut: u64) -> bool {
        let (port, route) = (self.slots[s as usize].port, self.slots[s as usize].route);
        let Some(per) = self.app(port, route).cloned() else {
            // Appareil disparu : erreur de transaction, endpoint arrêté.
            self.slots[s as usize].halte = true;
            self.etat_ep(s, 1, Some(2));
            self.evenement(Trb::neuf(statut, 4 << 24, trb::EV_TRANSFERT, (s as u32) << 24 | 1 << 16));
            return true;
        };
        let req = p[1];
        let haut = p[3];
        let ev = |cc: u8, ptr: u64, res: u32| Trb::neuf(ptr, (cc as u32) << 24 | res, trb::EV_TRANSFERT, (s as u32) << 24 | 1 << 16);
        if per.stall == Some((req, haut)) {
            let ptr = d.map_or(statut, |x| x.0) - if self.fautes.stall_sur_demande { 16 } else { 0 };
            self.slots[s as usize].halte = true;
            let out = self.slots[s as usize].sortie;
            let c = self.ctx();
            let d0 = self.l32(out + c);
            self.e32(out + c, (d0 & !7) | 2);
            self.evenement(ev(6, ptr, 0));
            return true;
        }
        let reponse: Vec<u8> = match (p[0], req, haut) {
            (0x80, 6, 1) => per.device.to_vec(),
            (0x80, 6, 2) => {
                if let Some(c) = &per.config_seconde {
                    self.app(port, route).unwrap().config = c.clone();
                }
                per.config.clone()
            }
            (0x81, 6, 0x22) => per.rapport.clone(),
            (0x80, 0, _) => vec![per.hub.as_ref().is_some_and(|h| h.autonome) as u8, 0],
            (0x02, 1, _) => {
                self.journal.push(format!("CLEAR_HALT {:#x}", p[4]));
                vec![]
            }
            (0x21, 0x0a | 0x0b, _) => {
                self.journal.push(format!("HID {:#x}", p[1]));
                vec![]
            }
            (0xa0, 6, 0x29) => vec![9, 0x29, per.hub.as_ref().unwrap().ports.len() as u8, 0x20, 0, 10, 0, 0, 0xff],
            (0xa0, 6, 0x2a) => vec![12, 0x2a, per.hub.as_ref().unwrap().ports.len() as u8, 0, 0, 10, 0, 0, 0, 0, 0, 0],
            (0xa0, 0, _) => vec![0; 4],
            (0xa3, 0, _) => {
                let x = &per.hub.as_ref().unwrap().ports[p[4] as usize - 1];
                [x.etat.to_le_bytes(), x.change.to_le_bytes()].concat()
            }
            (0x20, 12, _) => {
                self.journal.push(format!("SET_HUB_DEPTH {}", p[2]));
                vec![]
            }
            (0x23, 1 | 3, _) => {
                let x = &mut self.app(port, route).unwrap().hub.as_mut().unwrap().ports[p[4] as usize - 1];
                match (p[1], p[2]) {
                    (3, 8) => x.etat |= 0x100,
                    (3, 4) => {
                        if x.app.is_some() {
                            x.etat |= 2;
                            x.change |= 1 << 4;
                        }
                    }
                    (1, 16..=20) => x.change &= !(1 << (p[2] - 16)),
                    q => panic!("requête de port inattendue {q:?}"),
                }
                vec![]
            }
            (0x00, 9, _) => {
                self.journal.push(format!("SET_CONFIGURATION {}", p[2]));
                vec![]
            }
            _ => panic!("requête inattendue {p:?}"),
        };
        if let Some((ici, tampon, l, isp)) = d {
            let n = reponse.len().min(l as usize);
            for (i, b) in reponse[..n].iter().enumerate() {
                let o = self.p(tampon) + i;
                self.arene[o] = *b;
            }
            if (n as u32) < l && isp {
                self.evenement(ev(13, ici, l - n as u32 + per.residu_faux));
            }
        }
        self.evenement(ev(1, statut, 0));
        false
    }
}

trait AvecPort {
    fn avec_port(self, p: u8) -> Self;
}
impl AvecPort for Trb {
    fn avec_port(mut self, p: u8) -> Self {
        self.d[0] = (p as u32) << 24;
        self
    }
}

impl Materiel for Faux {
    fn lire32(&mut self, off: u32) -> u32 {
        let op = CAPLEN;
        match off {
            0x00 => CAPLEN | 0x0110 << 16,
            0x04 => 32 | 1 << 8 | 8 << 24,
            0x08 => {
                let n = self.fautes.scratchpad;
                (n & 0x1f) << 27 | ((n >> 5) & 0x1f) << 21 | 1 << 4
            }
            0x10 => (!self.fautes.sans_ac64) as u32 | (self.fautes.csz64 as u32) << 2 | (XECP / 4) << 16,
            0x14 => DBOFF,
            0x18 => RTSOFF,
            x if x == XECP => {
                self.lectures_legacy += 1;
                if let Some(n) = self.fautes.bios {
                    if self.legacy & 1 << 24 != 0 && self.lectures_legacy > n {
                        self.legacy &= !(1 << 16);
                    }
                }
                1 | 4 << 8 | self.legacy
            }
            x if x == XECP + 4 => 0,
            x if x == XECP + 16 => 2 | 8 << 8 | 0x0200 << 16, // USB 2.0, suivant à +8 mots
            x if x == XECP + 16 + 4 => 0x2042_5355,
            x if x == XECP + 16 + 8 => 1 | 4 << 8,
            x if x == XECP + 48 => 2 | 0x0300 << 16,
            x if x == XECP + 48 + 4 => 0x2042_5355,
            x if x == XECP + 48 + 8 => 5 | 4 << 8,
            x if x == op => self.usbcmd,
            x if x == op + 4 => self.usbsts,
            x if x == op + 8 => 1,
            x if x == op + 0x38 => self.config,
            x if x >= op + 0x400 && x < op + 0x480 && (x - op - 0x400) % 16 == 0 => self.portsc[((x - op - 0x400) / 16) as usize],
            x if x >= op + 0x400 && x < op + 0x480 => 0,
            _ => 0,
        }
    }

    fn ecrire32(&mut self, off: u32, v: u32) {
        let op = CAPLEN;
        let ir = RTSOFF + 0x20;
        match off {
            x if x == XECP => self.legacy = (self.legacy & 1 << 16) | (v & 1 << 24),
            x if x == XECP + 4 => {}
            x if x == op => {
                if v & 2 != 0 {
                    if !self.fautes.reset_bloque {
                        self.usbcmd = 0;
                        self.usbsts = 1;
                        self.config = 0;
                        self.ev_idx = 0;
                        self.ev_cycle = true;
                    } else {
                        self.usbcmd = 2;
                        self.usbsts = 1 | 1 << 11;
                    }
                    return;
                }
                assert!(self.usbsts & 1 << 11 == 0, "écriture USBCMD avec CNR");
                self.usbcmd = v;
                if v & 1 != 0 {
                    self.usbsts &= !1;
                    while let Some(t) = self.file.pop_front() {
                        self.evenement(t);
                    }
                } else {
                    self.usbsts |= 1;
                }
            }
            x if x == op + 4 => self.usbsts &= !(v & (1 << 3 | 1 << 4)),
            x if x == op + 0x18 => {
                assert!(self.usbcmd & 1 == 0, "CRCR écrit en marche");
                self.crcr = (self.crcr & !0xffff_ffff) | v as u64;
            }
            x if x == op + 0x1c => {
                self.crcr = (self.crcr & 0xffff_ffff) | (v as u64) << 32;
                self.cmd_deq = self.crcr & !0x3f;
                self.cmd_ccs = self.crcr & 1 != 0;
            }
            x if x == op + 0x30 => self.dcbaap = (self.dcbaap & !0xffff_ffff) | v as u64,
            x if x == op + 0x34 => {
                self.dcbaap = (self.dcbaap & 0xffff_ffff) | (v as u64) << 32;
                if self.fautes.scratchpad > 0 {
                    let tab = self.l64(self.dcbaap);
                    for i in 0..self.fautes.scratchpad as u64 {
                        let page = self.l64(tab + i * 8);
                        assert!(page % 4096 == 0 && page != 0, "page scratchpad");
                        self.scratch_vus += 1;
                    }
                }
            }
            x if x == op + 0x38 => self.config = v,
            x if x >= op + 0x400 && x < op + 0x480 && (x - op - 0x400) % 16 == 0 => {
                let i = ((x - op - 0x400) / 16) as usize;
                let mut p = self.portsc[i];
                assert!(v & 2 == 0, "PED écrit à 1 (désactivation involontaire)");
                p &= !(v & 0x00fe_0000);
                if v & 1 << 4 != 0 {
                    assert!(i < 4, "reset USB2 demandé sur un port USB3");
                    if p & 1 != 0 {
                        p |= 2 | 1 << 21;
                        self.evenement(Trb::neuf(0, 1 << 24, trb::EV_PORT, 0).avec_port(i as u8 + 1));
                    }
                }
                self.portsc[i] = p;
            }
            x if x == ir => {}
            x if x == ir + 4 => {}
            x if x == ir + 8 => self.erstsz = v,
            x if x == ir + 0x10 => self.erstba = (self.erstba & !0xffff_ffff) | v as u64,
            x if x == ir + 0x14 => {
                self.erstba = (self.erstba & 0xffff_ffff) | (v as u64) << 32;
                assert!(self.erstsz == 1, "ERSTSZ doit précéder ERSTBA");
            }
            x if x == ir + 0x18 => self.erdp = (self.erdp & !0xffff_ffff) | v as u64,
            x if x == ir + 0x1c => self.erdp = (self.erdp & 0xffff_ffff) | (v as u64) << 32,
            x if x == DBOFF => {
                assert!(self.usbcmd & 1 != 0, "doorbell contrôleur arrêté");
                self.executer_commandes()
            }
            x if x > DBOFF && x <= DBOFF + 4 * 32 => {
                let s = ((x - DBOFF) / 4) as u8;
                if v == 1 { self.ep0(s) } else { self.ep(s, v as u8) }
            }
            _ => panic!("écriture inattendue {off:#x} = {v:#x}"),
        }
    }

    fn dma(&mut self, octets: usize, align: usize) -> Result<Dma, Erreur> {
        let mut o = (self.suivant + align - 1) & !(align - 1);
        if (o >> 16) != ((o + octets - 1) >> 16) {
            o = (o + 0xffff) & !0xffff;
        }
        if self.fautes.dma_frontiere {
            o = 0x1_0000 - 32;
            self.fautes.dma_frontiere = false;
        }
        if o + octets > ARENE {
            return Err(Erreur::Memoire);
        }
        self.suivant = o + octets;
        let iova = if self.fautes.iova_haute { 0x1_0000_0000 } else { IOVA0 } + o as u64;
        Ok(Dma { iova, ptr: unsafe { self.arene.as_mut_ptr().add(o) }, octets })
    }

    fn attendre_us(&mut self, us: u32) {
        self.temps_us += us as u64;
    }
}
