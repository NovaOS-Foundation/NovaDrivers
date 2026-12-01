// SPDX-License-Identifier: MIT
//! Point de terminaison privé de calcul. Le pair est le courtier délégué à l'incarnation.
//! Les requêtes transportent des copies CPU, jamais une fenêtre MMIO ou de mémoire DMA.
#![no_std]
#![no_main]
#![allow(dead_code)]
#[path = "../ethernet/canal.rs"]
mod canal;
#[path = "../storage/runtime.rs"]
mod runtime;
use canal::{Canal, require};
use ethernet_pci::{
    domaine::{Carte, Region, Sens},
    port::Port,
    selection::{self, Famille, Selection},
    silicium::{self},
};
use ethernet_v1::Binding;
use runtime::*;

const FAMILLE: Famille = if cfg!(famille_alx) {
    Famille::Alx
} else {
    Famille::E1000e
};
const SERVICE: u64 = 0x4554485043490001;
fn mot(b: &[u8]) -> u64 {
    u64::from_le_bytes(b[..8].try_into().unwrap())
}
fn dword(b: &[u8]) -> u32 {
    u32::from_le_bytes(b[..4].try_into().unwrap())
}

fn ouvrir(bytes: &[u8], bail: Binding) -> Result<Port> {
    require(bytes.len() == 66 && bytes[0] == 1)?;
    let id = dword(&bytes[1..]);
    let Selection::Modele(p) =
        selection::choisir(dword(&bytes[6..]), id as u16, (id >> 16) as u16, bytes[5])
    else {
        return Err(REFUSED);
    };
    require(p.famille() == FAMILLE)?;
    let station =
        silicium::station(p, dword(&bytes[10..]), dword(&bytes[14..])).map_err(|_| REFUSED)?;
    let pair = bytes[18..24].try_into().unwrap();
    let ethertype = u16::from_be_bytes(bytes[24..26].try_into().unwrap());
    let region = |pos, pages, sens| Region {
        base: mot(&bytes[pos..]),
        pages,
        sens,
    };
    let (sens, retours) = match FAMILLE {
        Famille::Alx => (Sens::Lire, Some(region(42, 1, Sens::Ecrire))),
        Famille::E1000e => {
            require(mot(&bytes[42..]) == 0)?;
            (Sens::DescripteurMixte, None)
        }
    };
    let carte = Carte {
        tx: region(26, 1, sens),
        rx: region(34, 1, sens),
        retours,
        donnees_tx: region(50, 128, Sens::Lire),
        donnees_rx: region(58, 128, Sens::Ecrire),
    };
    Port::ouvrir(p, bail, carte, station, pair, ethertype).map_err(|_| REFUSED)
}

#[path = "../ethernet/backend.rs"]
mod backend;
#[path = "../ethernet/servir_backend.rs"]
mod commun;
mod mediateur;
#[cfg(courtier_natif_q35)]
mod natif;

#[unsafe(no_mangle)]
extern "C" fn run() -> ! {
    #[cfg(courtier_natif_q35)]
    if config(0)==u64::from_le_bytes(*b"NVTD8257") {exit(natif::executer().err().unwrap_or(OK));}
    #[cfg(identification_passive)]
    if config(0) == 0x4e56413850434931 {
        let ident = config(1);
        let classe = config(2);
        let resultat = selection::choisir((classe >> 8) as u32, ident as u16,
                                          (ident >> 16) as u16, classe as u8);
        let sans_cap = call(IPC_BOOTSTRAP, 0, 0, 0).status == DENIED;
        exit(if sans_cap && matches!(resultat, Selection::Modele(p) if p.famille() == FAMILLE) {
            0
        } else { REFUSED });
    }
    if config(0) != SERVICE {
        exit(DENIED);
    }
    let mut boot = [0; 16];
    boot[..8].copy_from_slice(&config(7).to_le_bytes());
    boot[8..].copy_from_slice(&config(8).to_le_bytes());
    let bail = Binding {
        boot,
        port: config(1),
        owner: config(5),
        incarnation: config(18),
        channel: config(9),
        epoch: config(2),
    };
    let resultat = (|| {
        let front = Canal::new(config(15), config(14), config(14))?;
        let hw = Canal::new(config(12), config(13), config(12))?;
        require(front.tx != hw.tx && front.tx != hw.rx && front.rx != hw.tx && front.rx != hw.rx)?;
        commun::servir(front, || mediateur::Adaptateur::ouvrir(hw, bail))
    })();
    exit(resultat.err().unwrap_or(OK))
}
