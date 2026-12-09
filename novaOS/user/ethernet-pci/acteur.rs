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

#[cfg(not(bail_ram))]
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

// Transport de qualification privé. Cet ELF n'est pas un profil Live.
// Les deux rôles ont des espaces distincts. La clé numérique connue du
// client ne délègue aucun droit dans sa table locale.
#[cfg(bail_ram)]
mod isole {
    use super::portail_ram::PORTAL;
    use super::runtime::*;
    use ethernet_pci::{
        domaine::{Carte, Region, Sens::*},
        port::{Acquit, Completion, Cycle, Port},
        selection::{self, Profil, Selection},
        silicium::{Lien, Rx},
    };
    use ethernet_v1::Binding;

    #[repr(align(8))]
    struct Fil([u8; 128]);
    impl Fil {
        fn neuf(op: u8, g: u64) -> Self {
            let mut w = Self([0; 128]);
            w.0[0] = op;
            w.0[8..16].copy_from_slice(&g.to_le_bytes());
            w
        }
        fn appel(&mut self, cle: u64) -> Result<()> {
            let v = value(call(PORTAL, cle, self.0.as_mut_ptr() as u64, 128))?;
            if v != 128 {
                return Err(REFUSED);
            }
            Ok(())
        }
    }
    fn exiger(v: bool) -> Result<()> {
        v.then_some(()).ok_or(REFUSED)
    }
    fn moteur<T>(r: core::result::Result<T, ethernet_pci::silicium::Erreur>) -> Result<T> {
        r.map_err(|_| REFUSED)
    }
    fn recevoir(g: u64) -> Result<[u8; 60]> {
        let m = receive_for(config(6), 2500)?;
        exiger(m.kind == 1 && m.tag == g && m.len == 60 && m.handle == 0)?;
        Ok(m.payload[..60].try_into().unwrap())
    }
    fn client(g: u64, cas: u64) -> Result<()> {
        exiger(Fil::neuf(2, g).appel(config(4)) == Err(DENIED))?;
        let mut t = [0u8; 60];
        t[..14].copy_from_slice(&[2, 0, 0, 0, 0, 2, 2, 0, 0, 0, 0, 1, 0x88, 0xb5]);
        t[14..22].copy_from_slice(&g.to_le_bytes());
        for (i, v) in t[22..].iter_mut().enumerate() {
            *v = (i as u8) ^ (g as u8);
        }
        send_for(config(5), g, &t, 2500)?;
        if cas == 0 {
            t[5] = 1;
            t[11] = 2;
            for v in &mut t[22..] {
                *v ^= 0xa5;
            }
            exiger(recevoir(g)? == t)?;
        }
        Ok(())
    }

    pub(super) fn executer() -> Result<()> {
        #[cfg(target_arch = "x86_64")]
        {
            let cs: u16;
            // Lecture du sélecteur courant, sans accès à la mémoire.
            unsafe {
                core::arch::asm!("mov {0:x},cs",out(reg) cs,options(nomem,nostack,preserves_flags));
            }
            exiger(cs & 3 == 3)?;
        }
        let (cas, g, cle) = (config(2), config(3), config(4));
        if config(0) == 2 {
            return client(g, cas);
        }
        exiger(config(0) == 1)?;
        let intel = config(1) == 1;
        let (vendor, device, revision) = if intel {
            (0x8086, 0x15fc, 0x20)
        } else {
            (0x1969, 0xe0a1, 0x10)
        };
        let Selection::Modele(p) = selection::choisir(0x020000, vendor, device, revision) else {
            return Err(REFUSED);
        };
        exiger(
            p == if intel {
                Profil::I219Tgp
            } else {
                Profil::AlxB0
            },
        )?;
        let b = Binding {
            boot: *b"LAB-PRIVE-RAM-01",
            port: 1,
            owner: config(8),
            incarnation: g,
            channel: cle,
            epoch: g,
        };
        let desc = if intel { DescripteurMixte } else { Lire };
        let region = |base, pages, sens| Region { base, pages, sens };
        let carte = Carte {
            tx: region(4096, 1, desc),
            rx: region(8192, 1, desc),
            retours: (!intel).then_some(region(12288, 1, Ecrire)),
            donnees_tx: region(0x100000, 128, Lire),
            donnees_rx: region(0x200000, 128, Ecrire),
        };
        let mut port = moteur(Port::ouvrir(
            p,
            b,
            carte,
            [2, 0, 0, 0, 0, 1],
            [2, 0, 0, 0, 0, 2],
            0x88b5,
        ))?;
        // Calcul du plan de bases et décodage de deux BMSR de fixture. Aucun MDIO réel.
        for i in 0..=10 {
            exiger(moteur(port.configuration_anneaux(b, i))?.is_some() == (i < 10))?;
        }
        let mut cycle = moteur(Cycle::prendre(port, b))?;
        exiger(
            moteur(cycle.lien(b, [0, 0x24], if intel { 0x83 } else { 0xa800 }))?
                == Lien::Actif {
                    mbits: 1000,
                    duplex: true,
                },
        )?;
        let t = recevoir(g)?;
        if config(7) != 0 {
            exiger(Fil::neuf(2, g).appel(config(7)) == Err(DENIED))?;
        }
        let mut w = Fil::neuf(1, g);
        let rx = moteur(cycle.preter_rx(b))?;
        let tx = moteur(cycle.emettre(b, 0, &t, &mut w.0[48..108]))?;
        exiger(tx.index == 0 && rx.index == 0 && tx.serie == 1 && rx.serie == 1)?;
        w.0[16..32].copy_from_slice(&tx.octets);
        w.0[32..48].copy_from_slice(&rx.octets);
        w.appel(cle)?;
        if cas == 1 {
            return Err(REFUSED);
        } // sortie prématurée avec prêt et TX en vol
        if cas == 2 {
            exiger(Fil::neuf(2, g - 1).appel(cle) == Err(REFUSED))?;
            return exiger(Fil::neuf(2, g).appel(cle) == Err(REVOKED));
        }
        let mut r = Fil::neuf(2, g);
        r.appel(cle)?;
        let w = &r.0;
        exiger(w[..16] == Fil::neuf(2, g).0[..16] && w[120..] == [0; 8])?;
        let n = u64::from_le_bytes(w[112..120].try_into().unwrap());
        let cause = u32::from_le_bytes(w[108..112].try_into().unwrap());
        let irq = moteur(cycle.signaler(b, n, cause))?;
        exiger(irq.tx && irq.rx && !irq.lien && cycle.etat().tx == [0, 1])?;
        moteur(cycle.acquitter(
            b,
            n,
            if intel {
                Acquit::LectureIcr
            } else {
                Acquit::Alx {
                    mac: Some(cause),
                    phy: false,
                }
            },
        ))?;
        let fin = if intel {
            Completion::Intel {
                index: 0,
                serie: n,
                dd: w[16..32].try_into().unwrap(),
            }
        } else {
            exiger(w[18..32] == [0; 14])?;
            Completion::Alx {
                consommateur: u16::from_le_bytes(w[16..18].try_into().unwrap()),
                serie: n,
            }
        };
        exiger(moteur(cycle.completer(b, fin))? == 1)?;
        exiger(
            moteur(cycle.recevoir(b, 0, n, w[32..48].try_into().unwrap(), &w[48..108]))?
                == Rx::Trame(60),
        )?;
        let soldes = cycle.sceller(b).ok_or(REFUSED)?;
        let mut fin = Fil::neuf(3, g);
        fin.0[16..24].copy_from_slice(&soldes[0].to_le_bytes());
        fin.0[24..32].copy_from_slice(&soldes[1].to_le_bytes());
        fin.appel(cle)?;
        exiger(fin.appel(cle) == Err(REVOKED))?;
        send_for(config(5), g, &w[48..108], 2500)
    }
}
#[cfg(bail_ram)]
#[path = "../../abi/generated/block.rs"]
mod portail_ram;

#[cfg(bail_ram)]
#[unsafe(no_mangle)]
extern "C" fn run() -> ! {
    exit(isole::executer().err().unwrap_or(OK))
}
