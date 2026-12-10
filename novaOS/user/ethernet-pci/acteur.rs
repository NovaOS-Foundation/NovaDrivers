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
        phy,
        port::{Acquit, Completion, Cycle, Port},
        registres,
        selection::{self, Profil, Selection},
        silicium::{self, Lien, Rx},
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
    fn entier(w: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(w[i..i + 4].try_into().unwrap())
    }
    fn proposition(w: &mut [u8], e: registres::Ecriture) {
        w[..2].copy_from_slice(&e.offset.to_le_bytes());
        w[2] = e.bits;
        w[4..8].copy_from_slice(&e.valeur.to_le_bytes());
    }
    fn moteurs(p: Profil, g: u64, cle: u64, lien: Option<Lien>) -> Result<()> {
        let mut w = Fil::neuf(if lien.is_some() { 7 } else { 8 }, g);
        for i in 0..=4 {
            let champ = match lien {
                Some(l) => moteur(registres::moteurs(p, l, i))?,
                None => registres::arret(p, i),
            };
            let Some(c) = champ else { return w.appel(cle) };
            exiger(i < 4)?;
            let a = 16 + 12 * i;
            w.0[a..a + 2].copy_from_slice(&c.offset.to_le_bytes());
            w.0[a + 4..a + 8].copy_from_slice(&c.masque.to_le_bytes());
            w.0[a + 8..a + 12].copy_from_slice(&c.bits.to_le_bytes());
        }
        Err(REFUSED)
    }
    struct Dialogue {
        g: u64,
        cle: u64,
        intel: bool,
    }
    impl Dialogue {
        fn question(&self, reg: u32, cmd: u32) -> Option<u32> {
            let mut w = Fil::neuf(6, self.g);
            w.0[16..20].copy_from_slice(&reg.to_le_bytes());
            w.0[20..24].copy_from_slice(&cmd.to_le_bytes());
            w.appel(self.cle).ok()?;
            Some(entier(&w.0, 24))
        }
    }
    impl phy::Canal for Dialogue {
        fn lire(&mut self, _: u8, commande: u32) -> Option<u32> {
            self.question(if self.intel { 0x20 } else { 0x1414 }, commande)
        }
        fn statut_mac(&mut self) -> Option<u32> {
            if self.intel {
                self.question(8, 0)
            } else {
                None
            }
        }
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

        for serie in 1u64..=if cas == 0 { 257 } else { 1 } {
            t[22..30].copy_from_slice(&serie.to_le_bytes());
            send_for(config(5), g, &t, 2500)?;
            if cas == 0 {
                let mut attendu = t;
                attendu[5] = 1;
                attendu[11] = 2;
                for v in &mut attendu[22..] {
                    *v ^= 0xa5;
                }
                exiger(recevoir(g)? == attendu)?;
            }
        }
        Ok(())
    }

    // Deux prêts publiés avant activation. La queue Intel commence à
    // zéro. Ne pas dépendre de l'effet d'une première écriture RDT=0.
    fn offrir(c: &mut Cycle, b: Binding, p: Profil, g: u64, cle: u64) -> Result<()> {
        let d = moteur(c.preter_rx(b))?;
        let mut r = Fil::neuf(9, g);
        r.0[16..24].copy_from_slice(&d.serie.to_le_bytes());
        r.0[24..40].copy_from_slice(&d.octets);
        proposition(&mut r.0[40..], registres::producteur(p, false, d.index));
        r.appel(cle)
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
        let mut mac = Fil::neuf(4, g);
        let [a, z] = registres::registres_station(p).map(u32::from);
        mac.0[16..20].copy_from_slice(&a.to_le_bytes());
        mac.0[20..24].copy_from_slice(&z.to_le_bytes());
        mac.appel(cle)?;
        let station = moteur(silicium::station(p, entier(&mac.0, 24), entier(&mac.0, 28)))?;
        let mut port = moteur(Port::ouvrir(
            p,
            b,
            carte,
            station,
            [2, 0, 0, 0, 0, 2],
            0x88b5,
        ))?;
        let mut retour = Err(REFUSED);
        let soumission = port.soumettre_anneaux(b, |lot| {
            let mut plan = Fil::neuf(5, g);
            for (i, &e) in lot.iter().enumerate() {
                proposition(&mut plan.0[16 + i * 8..], e);
            }
            retour = plan.appel(cle);
            retour.is_ok()
        });
        // Conserver le motif IPC en cas de refus du courtier.
        retour?;
        moteur(soumission)?;
        let mut cycle = moteur(Cycle::prendre(port, b))?;
        // Identité réservée à cette fixture, jamais utilisée pour sélectionner du matériel.
        let lien = moteur(cycle.sonder_negocie(b, 0x12345670, &mut Dialogue { g, cle, intel }))?;
        exiger(
            lien == Lien::Actif {
                mbits: 1000,
                duplex: true,
            },
        )?;
        offrir(&mut cycle, b, p, g, cle)?;
        offrir(&mut cycle, b, p, g, cle)?;
        moteurs(p, g, cle, Some(lien))?;
        let total = if cas == 0 { 257u64 } else { 1 };
        let mut derniere = [0u8; 60];
        for serie in 1..=total {
            let t = recevoir(g)?;
            exiger(t[22..30] == serie.to_le_bytes())?;
            if serie == 1 && config(7) != 0 {
                exiger(Fil::neuf(2, g).appel(config(7)) == Err(DENIED))?;
            }
            if serie > 1 {
                offrir(&mut cycle, b, p, g, cle)?;
            }
            let mut w = Fil::neuf(1, g);
            let tx = moteur(cycle.emettre(b, 0, &t, &mut w.0[48..108]))?;
            let index = (serie - 1) as u8;
            exiger(tx.index == index && tx.serie == serie)?;
            w.0[16..32].copy_from_slice(&tx.octets);
            w.0[32..40].copy_from_slice(&tx.serie.to_le_bytes());
            proposition(&mut w.0[116..], registres::producteur(p, true, index));
            w.appel(cle)?;
            if cas == 1 {
                return Err(REFUSED);
            } // sortie prématurée avec prêt et TX en vol
            if cas == 2 {
                exiger(Fil::neuf(2, g - 1).appel(cle) == Err(REFUSED))?;
                return exiger(Fil::neuf(2, g).appel(cle) == Err(REVOKED));
            }
            if !intel {
                moteur(cycle.attendre_alx(b, 10 + 3 * (serie - 1), 12 + 3 * (serie - 1)))?;
            }
            if cas == 3 {
                exiger(!intel)?;
                for t in [11u64, 12] {
                    let mut r = Fil::neuf(2, g);
                    r.appel(cle)?;
                    // Un consommateur qui avance ne livre aucune interruption.
                    exiger(
                        r.0[16] == 1
                            && r.0[17..120].iter().all(|&x| x == 0)
                            && r.0[120..] == t.to_le_bytes(),
                    )?;
                    let evenement = cycle.reception_alx(b, t, None);
                    if t < 12 {
                        exiger(moteur(evenement)?.is_none())?
                    } else {
                        exiger(matches!(evenement, Err(silicium::Erreur::Quarantaine)))?
                    }
                }
                // Contre-épreuve locale, sans prétendre avoir livré une MSI.
                exiger(cycle.reception_alx(b, 13, Some((1, 0x18000))).is_err())?;
                exiger(cycle.sceller(b).is_none())?;
                moteurs(p, g, cle, None)?;
                exiger(Fil::neuf(3, g).appel(cle) == Err(REFUSED))?;
                return exiger(Fil::neuf(2, g).appel(cle) == Err(REVOKED));
            }
            let mut r = Fil::neuf(2, g);
            r.appel(cle)?;
            let w = &r.0;
            exiger(w[..16] == Fil::neuf(2, g).0[..16] && w[120..] == [0; 8])?;
            let n = u64::from_le_bytes(w[112..120].try_into().unwrap());
            let cause = u32::from_le_bytes(w[108..112].try_into().unwrap());
            let irq = if intel {
                moteur(cycle.signaler(b, n, cause))?
            } else {
                moteur(cycle.reception_alx(b, 11 + 3 * (serie - 1), Some((n, cause))))?
                    .ok_or(REFUSED)?
            };
            exiger(irq.tx && irq.rx && !irq.lien && cycle.etat().tx == [serie - 1, serie])?;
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
                    index,
                    serie,
                    dd: w[16..32].try_into().unwrap(),
                }
            } else {
                exiger(w[18..32] == [0; 14])?;
                Completion::Alx {
                    consommateur: u16::from_le_bytes(w[16..18].try_into().unwrap()),
                    serie,
                }
            };
            exiger(moteur(cycle.completer(b, fin))? == 1)?;
            exiger(
                moteur(cycle.recevoir(
                    b,
                    index,
                    serie,
                    w[32..48].try_into().unwrap(),
                    &w[48..108],
                ))? == Rx::Trame(60),
            )?;
            derniere.copy_from_slice(&w[48..108]);
            if cas == 0 && serie < total {
                send_for(config(5), g, &derniere, 2500)?;
            }
        }
        moteurs(p, g, cle, None)?;
        let soldes = cycle.sceller(b).ok_or(REFUSED)?;
        let mut fin = Fil::neuf(3, g);
        fin.0[16..24].copy_from_slice(&soldes[0].to_le_bytes());
        fin.0[24..32].copy_from_slice(&soldes[1].to_le_bytes());
        if cas == 4 {
            exiger(fin.appel(cle) == Err(REFUSED))?;
            return exiger(fin.appel(cle) == Err(REVOKED));
        }
        fin.appel(cle)?;
        exiger(fin.appel(cle) == Err(REVOKED))?;
        send_for(config(5), g, &derniere, 2500)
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
