// SPDX-License-Identifier: MIT
//! Banc de fuzzing de la pile USB de NovaOS, sur l'hôte.
//!
//! Le vrai pilote et le vrai côté noyau tournent face à un contrôleur simulé honnête et à
//! des appareils qui mentent. L'entrée choisit les appareils, leurs mensonges et les gestes
//! de l'utilisateur. Un essai échoue s'il fait paniquer l'un des deux, si le noyau refuse un
//! accès du pilote, si le pilote abandonne, ou si une règle de sécurité est franchie.
#![allow(clippy::all)]
extern crate alloc;

/// Les cinq cibles. Une entrée d'une cible n'a pas de sens pour une autre.
pub const CIBLES: [&str; 5] = ["pilote", "controleur", "noyau", "descripteurs", "stockage"];
pub fn jouer(cible: &str, d: &[u8]) -> Option<monde::Bilan> {
    use materiel::Mode;
    Some(match cible {
        "pilote" => monde::essai(d, Mode::Appareils),
        "controleur" => monde::essai(d, Mode::Controleur),
        "noyau" => monde::essai(d, Mode::Pilote),
        "descripteurs" => {
            pieces::descripteurs(d);
            return None;
        }
        "stockage" => {
            pieces::stockage(d);
            return None;
        }
        x => panic!("cible inconnue : {x}"),
    })
}


pub mod disque;
pub mod materiel;
pub mod monde;
pub mod pieces;

pub mod hal {
    pub fn log(a: core::fmt::Arguments<'_>) {
        if crate::monde::bavard() {
            eprintln!("[{:>9} ms] {a}", crate::monde::us() / 1000);
        }
    }
    pub mod timer {
        pub fn counter_hz() -> u64 {
            1_000_000
        }
        pub fn counter() -> u64 {
            crate::monde::avancer(500);
            crate::monde::us()
        }
    }
}
pub mod alea {
    pub fn u64() -> u64 {
        crate::monde::alea()
    }
}
pub mod memory {
    pub const IO_BASE: u64 = 0xffff_c900_0000_0000;
    pub fn map_io(_: u64, _: u64) -> Result<(), ()> {
        Ok(())
    }
    pub fn pin_dma() -> Result<(u64, usize), ()> {
        Ok((crate::materiel::page_neuve(), 0))
    }
    pub unsafe fn release_dma(_: u64) {}
}
pub mod sched {
    pub const HZ: u32 = 250;
    pub fn ticks() -> u64 {
        crate::monde::us() / 4000
    }
    pub fn sleep(n: u64) {
        crate::monde::dormir(n)
    }
    pub mod sync {
        /// Un verrou repris par son propre porteur figerait le noyau : ici, il échoue.
        pub struct Mutex<T>(std::sync::Mutex<T>);
        impl<T> Mutex<T> {
            pub const fn new(t: T) -> Self {
                Self(std::sync::Mutex::new(t))
            }
            pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
                match self.0.try_lock() {
                    Ok(g) => g,
                    Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
                    Err(_) => panic!("verrou du noyau déjà pris"),
                }
            }
        }
    }
}
pub mod hardware {
    pub mod pci_ports {
        pub fn port(rid: u16, o: usize, n: usize, v: Option<u32>) -> u32 {
            if rid != 0xa0 {
                return u32::MAX >> (32 - 8 * n);
            }
            crate::materiel::pci(o, n, v)
        }
    }
    pub mod garde_dma {
        pub mod permanente {
            pub struct Message {
                pub adresse: u32,
                pub donnee: u16,
            }
            pub struct Titre;
            pub fn prendre(_: u16) -> Result<Titre, ()> {
                Ok(Titre)
            }
            impl Titre {
                pub fn ouvrir(&mut self) -> Result<(), ()> {
                    Ok(())
                }
                pub fn poser(&mut self, n: usize, _: u64, _: u64) -> Result<u64, ()> {
                    Ok(crate::materiel::IOVA0 + 4096 * n as u64)
                }
                pub fn saine(&self) -> bool {
                    true
                }
                pub fn fermer(&mut self) -> Result<bool, ()> {
                    Ok(true)
                }
                pub fn router(&mut self, v: u8) -> Result<Message, ()> {
                    Ok(Message { adresse: 0xfee0_0000, donnee: v.into() })
                }
                pub fn derouter(&mut self) -> Result<(), ()> {
                    Ok(())
                }
                pub fn rendre(self) {}
            }
        }
    }
    include!(concat!(env!("OUT_DIR"), "/usb.rs"));
}
include!(concat!(env!("OUT_DIR"), "/pilote.rs"));
