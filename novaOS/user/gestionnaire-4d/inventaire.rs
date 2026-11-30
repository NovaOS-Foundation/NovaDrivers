// SPDX-License-Identifier: MIT
//! Entrée passive du gestionnaire. Le noyau fournit une identité, sans handle matériel.
#![no_std]
#![no_main]
#![allow(dead_code, unexpected_cfgs)]
extern crate alloc;
use runtime::*;
#[path = "../heap.rs"]
mod heap;
#[path = "../storage/runtime.rs"]
mod runtime;
fn allocation_probe() {}
// Les modules du catalogue utilisent le nom canonique de la crate.
#[path = "../../boot/diagnostic-5e/catalogue.rs"]
mod catalogue;
#[path = "../../boot/diagnostic-5w/ethernet.rs"]
mod ethernet;
#[path = "../../boot/preparation-a8/plan.rs"]
mod plan;
#[path = "../../boot/diagnostic-5w/selection.rs"]
mod selection;

fn choisir() -> Option<u64> {
    if config(0) != plan::REQUETE || call(IPC_BOOTSTRAP, 0, 0, 0).status != DENIED {
        return None;
    }
    let politique = catalogue::policy(3).ok()?;
    let generique = catalogue::catalog(&politique).ok()?;
    let ethernet = ethernet::catalogue(&politique).ok()?;
    match config(3) {
        0 => {
            let ident = u32::try_from(config(1)).ok()?;
            let classe = u32::try_from(config(2)).ok()?;
            let bus = novaos_catalogue::Bus::Pci {
                vendor: Some(ident as u16),
                device: Some((ident >> 16) as u16),
                revision: Some(classe as u8),
                subsystem_vendor: None,
                subsystem_device: None,
                class_base: Some((classe >> 24) as u8),
                subclass: Some((classe >> 16) as u8),
            };
            let commun = selection::select_pci(&generique, bus, "diagnostic.pci").ok()?;
            let (profil, _) =
                ethernet::diagnostic_identite(&ethernet, classe >> 8, ident, classe as u8).ok()?;
            use ethernet::pci::Profil::*;
            if let Some((p, signe)) = profil {
                let base = if p.famille() == ethernet::pci::Famille::Alx {
                    4
                } else {
                    8
                };
                let mut charge = [0; 32];
                for (i, b) in charge.chunks_exact_mut(8).enumerate() {
                    b.copy_from_slice(&config(base + i).to_le_bytes());
                }
                if charge != signe {
                    return None;
                }
            }
            match (commun.is_some(), profil.map(|(p, _)| p)) {
                (false, None) => Some(plan::AUCUN),
                (false, Some(AlxB0)) => Some(plan::ALX),
                (false, Some(I219Tgp)) => Some(plan::I219),
                (false, Some(I82574L)) => Some(plan::I82574),
                (true, None) => Some(plan::PLATEFORME),
                _ => None,
            }
        }
        typ @ (1 | 2) => {
            let nom = if typ == 1 { "ioapic" } else { "hpet" };
            match catalogue::select(&generique, "acpi", nom, nom) {
                Ok(Some(_)) => Some(plan::PLATEFORME),
                Ok(None) => Some(plan::AUCUN),
                Err(novaos_catalogue::Error::Conflict) => Some(plan::CONFLIT),
                Err(_) => None,
            }
        }
        _ => None,
    }
}
#[unsafe(no_mangle)]
extern "C" fn run() -> ! {
    exit(choisir().map_or(REFUSED, |code| plan::REPONSE | code))
}
