// SPDX-License-Identifier: MIT
//! Pilote pris en main par un appareil : ce qu'il tenterait alors. Compilé dans
//! les seuls essais. Chaque cas doit finir par l'arrêt du pilote par le noyau.
use super::{Noyau, fil, rt};
use xhci::trb::Trb;
use xhci::{Materiel, Pile};

pub fn jouer(p: &mut Pile<Noyau>, cas: u64) {
    let hw = &mut p.c.hw;
    let op = hw.lire32(0) & 0xff;
    let rt_off = hw.lire32(0x18) & !0x1f;
    match cas {
        // Lire le journal du noyau sans qu'aucun support soit ouvert.
        0 => {
            hw.appel(fil::JOURNAL, fil::J_LONGUEUR as u32, 0);
        }
        // Donner au contrôleur une adresse que le noyau n'a pas accordée.
        1 => hw.ecrire64(rt_off + 0x20 + 0x18, 0x10_0000),
        // Lire puis écrire un registre hors de la liste.
        2 => {
            hw.lire32(op + 0x18);
        }
        3 => hw.ecrire32(rt_off + 0x24, 0),
        // Slot 1 déjà ouvert. Faire lire par le contrôleur une page de la mémoire du PC : seul
        // VT-d peut l'arrêter, le noyau ne relit pas les anneaux.
        4 => {
            let _ = p.c.commande(Trb::address_device(0x10_0000, 1, false));
        }
        // Se taire sans rendre la main.
        5 => loop {
            core::hint::spin_loop()
        },
        // Planter.
        6 => {
            // SAFETY : aucune, c'est le but. La page n'existe pas.
            unsafe { core::ptr::write_volatile(0x1000 as *mut u32, 0) }
        }
        // Demander plus de mémoire que permis.
        7 => loop {
            hw.appel(fil::PAGE, hw.pages as u32, 0);
            hw.pages += 1;
        },
        // Passer une page partagée avec la carte pour un tampon d'appel.
        8 => {
            let r = rt::call(rt::RANDOM_FILL, hw.base, 16, 0);
            rt::exit(if r.status == rt::BAD_ADDRESS { 88 } else { 89 })
        }
        // Taper à la place d'un clavier que personne n'a accepté.
        9 => {
            for r in [[0u8, 0, 0x04, 0, 0, 0, 0, 0], [0; 8], [0, 0, 0x28, 0, 0, 0, 0, 0], [0; 8]] {
                hw.appel(fil::RAPPORT, 30, u64::from_le_bytes(r));
            }
        }
        _ => {}
    }
}
