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
#[cfg(not(bail_ram))]
use canal::Canal;
use canal::require;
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

#[cfg(oem_novanet_ram)]
#[path = "../../tests/ethernet_pci/net2/station_oem.rs"]
mod station_oem;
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
    if config(0) == u64::from_le_bytes(*b"NVTD8257") {
        exit(natif::executer().err().unwrap_or(OK));
    }
    #[cfg(identification_passive)]
    if config(0) == 0x4e56413850434931 {
        let ident = config(1);
        let classe = config(2);
        let resultat = selection::choisir(
            (classe >> 8) as u32,
            ident as u16,
            (ident >> 16) as u16,
            classe as u8,
        );
        let sans_cap = call(IPC_BOOTSTRAP, 0, 0, 0).status == DENIED;
        exit(
            if sans_cap && matches!(resultat, Selection::Modele(p) if p.famille() == FAMILLE) {
                0
            } else {
                REFUSED
            },
        );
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
        port::{Acquit, Completion, Cycle, Port, remise_ram},
        registres,
        selection::{self, Profil, Selection},
        silicium::{self, Rx},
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
        fn transmettre(&mut self, cle: u64) -> Result<u64> {
            value(call(PORTAL, cle, self.0.as_mut_ptr() as u64, 128))
        }
        fn appel(&mut self, cle: u64) -> Result<()> {
            let demande = self.0;
            let taille = self.transmettre(cle)?;
            exiger(remise_ram::retour(&demande, &self.0, taille))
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
    fn transmettre(cle: u64, ordre: [u8; 128]) -> Result<([u8; 128], u64)> {
        let mut fil = Fil(ordre);
        let taille = fil.transmettre(cle)?;
        Ok((fil.0, taille))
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
        // Identité réservée à cette fixture, jamais utilisée pour sélectionner du matériel.
        let mut cycle = moteur(Cycle::prendre(port, b))?
            .amorcer_ram(b, 0x12345670, &mut Dialogue { g, cle, intel }, |w| {
                transmettre(cle, w)
            })?
            .ok_or(REFUSED)?;
        let total = if cas == 0 { 257u64 } else { 1 };
        let mut derniere = [0u8; 60];
        for serie in 1..=total {
            let t = recevoir(g)?;
            exiger(t[22..30] == serie.to_le_bytes())?;
            if serie == 1 && config(7) != 0 {
                exiger(Fil::neuf(2, g).appel(config(7)) == Err(DENIED))?;
            }
            if serie > 1 {
                cycle = cycle
                    .offrir_ram(b, |w| transmettre(cle, w))?
                    .ok_or(REFUSED)?;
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
                Fil(remise_ram::commande(p, g, None).ok_or(REFUSED)?).appel(cle)?;
                exiger(Fil::neuf(3, g).appel(cle) == Err(REFUSED))?;
                return exiger(Fil::neuf(2, g).appel(cle) == Err(REVOKED));
            }
            let mut r = Fil::neuf(2, g);
            r.appel(cle)?;
            let w = &r.0;
            exiger(remise_ram::echo_avant_irq(p, g, serie, &tx.octets, &t, w))?;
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
        let soldes = cycle
            .arreter_series_ram(b, total, |ordre| transmettre(cle, ordre))?
            .ok_or(REFUSED)?;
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
// Le seul ELF de ce profil utilise le port NovaDrivers et l'appel PORTAL
// existants. Les champs privés décrivent des opérations, jamais un droit.
#[cfg(all(bail_ram, oem_ram, target_arch = "x86_64"))]
#[path = "../ethernet/ipv4.rs"]
mod ipv4_oem;
#[cfg(all(bail_ram, oem_ram, target_arch = "x86_64"))]
mod invite_oem {
    use super::ipv4_oem as ipv4;
    use super::{portail_ram::PORTAL, runtime::*};
    use ethernet_pci::{
        domaine::{Carte, Region, Sens::*},
        port::Port,
        selection::Profil,
        silicium::Rx,
    };
    use ethernet_v1::Binding;
    #[repr(align(8))]
    struct Fil([u8; 128]);
    impl Fil {
        fn neuf(op: u8, rx: bool) -> Self {
            let mut w = [0; 128];
            w[0] = op;
            w[1] = u8::from(rx);
            w[8..16].copy_from_slice(&config(3).to_le_bytes());
            w[16..24].copy_from_slice(&config(4).to_le_bytes());
            w[24] = u8::from(!matches!(op, 5 | 6 | 8));
            Self(w)
        }
        fn case(op: u8, rx: bool, rang: u64) -> Self {
            let mut f = Self::neuf(op, rx);
            f.0[2] = ((rang - 1) % 256) as u8;
            f.0[24..32].copy_from_slice(&rang.to_le_bytes());
            f
        }
        fn envoyer(&mut self) -> Result<()> {
            let n = value(call(PORTAL, config(1), self.0.as_mut_ptr() as u64, 128))?;
            if n == 128 && self.0[127] == 0xa5 {
                Ok(())
            } else {
                Err(REFUSED)
            }
        }
        fn mot(&self, i: usize) -> u64 {
            u64::from_le_bytes(self.0[i..i + 8].try_into().unwrap())
        }
    }
    fn exiger(x: bool) -> Result<()> {
        x.then_some(()).ok_or(REFUSED)
    }
    fn deposer(rx: bool, d: &ethernet_pci::port::Descripteur, charge: &[u8; 64]) -> Result<()> {
        let mut f = Fil::case(1, rx, d.serie);
        exiger(f.0[2] == d.index)?;
        f.0[3] = d.longueur;
        f.0[32..48].copy_from_slice(&d.octets);
        if !rx {
            f.0[48..112].copy_from_slice(charge);
        }
        f.envoyer()
    }
    fn recevoir_avis(p: &mut Port, b: Binding, alx: bool, rx: bool) -> Result<()> {
        let cause = match (alx, rx) {
            (true, true) => 0x10000,
            (true, false) => 0x8000,
            (false, true) => 128,
            (false, false) => 1,
        };
        verifier_avis(p, b, cause, !rx, rx)
    }
    fn verifier_avis(p: &mut Port, b: Binding, cause: u64, tx: bool, rx: bool) -> Result<()> {
        let m = receive_for(config(9), TIMEOUT)?;
        exiger(
            m.kind == 2
                && m.len == 0
                && m.aux == cause
                && m.handle == 0
                && m.tag == 0
                && m.payload == [0; 128],
        )?;
        let irq = p.irq(b, cause as u32).map_err(|_| REFUSED)?;
        exiger((irq.tx, irq.rx) == (tx, rx) && !irq.lien)
    }
    // Même sélecteur et même en-tête. Les octets de sortie au-delà de
    // la longueur livrée restent des sentinelles appartenant au pilote.
    #[repr(C, align(8))]
    struct Enveloppe {
        entete: Fil,
        corps: [u8; ethernet_v1::wire::FRAME],
        voisin: u8,
    }
    impl Enveloppe {
        fn neuve(op: u8, rx: bool, rang: u64) -> Self {
            Self { entete: Fil::case(op, rx, rang), corps: [0xcc; ethernet_v1::wire::FRAME], voisin: 0x7d }
        }
        fn envoyer(&mut self, n: usize) -> Result<usize> {
            exiger(n <= self.corps.len())?;
            let rep = value(call(PORTAL, config(1), self as *mut Self as u64, (128 + n) as u64))?;
            exiger(self.entete.0[127] == 0xa5 && self.voisin == 0x7d)?;
            usize::try_from(rep).map_err(|_| REFUSED)
        }
    }

    #[cfg(oem_auto_ram)]
    fn refus_apres_solde(carte: Carte, profil: Profil, trame: &[u8], tx_fin: u64, rx_fin: u64) -> Result<()> {
        use ethernet_pci::{geometrie::TAMPON, silicium::{decrire_rx, decrire_tx}};
        // Offres valides au rang suivant de chaque sens, sans crédit pris.
        let rang = tx_fin.checked_add(1).ok_or(REFUSED)?;
        let mut offre = Enveloppe::neuve(1, false, rang);
        let mut pret = Fil::case(1, true, rx_fin.checked_add(1).ok_or(REFUSED)?);
        let delta = u64::from(offre.entete.0[2]).checked_mul(TAMPON as u64).ok_or(REFUSED)?;
        let tx = carte.donnees_tx.base.checked_add(delta).ok_or(REFUSED)?;
        let rx = carte.donnees_rx.base.checked_add(u64::from(pret.0[2]).checked_mul(TAMPON as u64).ok_or(REFUSED)?).ok_or(REFUSED)?;
        let n = u16::try_from(trame.len()).map_err(|_| REFUSED)?;
        #[cfg(not(oem_novanet_ram))]
        exiger(n == 157)?;
        #[cfg(oem_novanet_ram)]
        exiger(super::station_oem::autorise(trame, true))?;
        offre.entete.0[3] = 16;
        offre.entete.0[4..6].copy_from_slice(&n.to_le_bytes());
        offre.entete.0[32..48].copy_from_slice(&decrire_tx(profil, tx, n));
        offre.corps[..trame.len()].copy_from_slice(trame);
        pret.0[3] = if profil == Profil::AlxB0 { 8 } else { 16 };
        pret.0[32..48].copy_from_slice(&decrire_rx(rx));
        exiger(offre.envoyer(trame.len()) == Err(REFUSED))?;
        exiger(offre.envoyer(trame.len()) == Err(REFUSED))?;
        exiger(pret.envoyer() == Err(REFUSED))?;
        exiger(Fil::case(2, false, rang).envoyer() == Err(REFUSED))?;
        exiger(receive_for(config(9), 0).err() == Some(WOULD_BLOCK))
    }

    #[cfg(oem_novanet_ram)]
    fn recolter(p: &mut Port, b: Binding, alx: bool, rx: bool, rang: u64, differe: bool) -> Result<Enveloppe> {
        #[cfg(oem_autonome_ram)]
        if matches!(rang, 257 | 513) {
            // Le même index ne valide pas l'avis de la génération précédente.
            exiger(Fil::case(2, rx, rang - 256).envoyer() == Err(REFUSED))?;
            exiger(receive_for(config(9), 0).err() == Some(WOULD_BLOCK))?;
        }
        if !differe {
            Fil::case(2, rx, rang).envoyer()?;
        }
        if rx && config(8) == 25 {
            exiger(receive_for(config(9), TIMEOUT).err() == Some(CANCELLED))?;
            exiger(Fil::case(4, true, rang).envoyer() == Err(DENIED))?;
            exiger(Fil::neuf(8, false).envoyer() == Err(DENIED))?;
            return Err(CANCELLED);
        }
        recevoir_avis(p, b, alx, rx)?;
        consulter(rx, rang)
    }

    #[cfg(oem_novanet_ram)]
    fn consulter(rx: bool, rang: u64) -> Result<Enveloppe> {
        let mut r = Enveloppe::neuve(3, rx, rang);
        let capacite = r.corps.len();
        r.entete.0[6..8].copy_from_slice(&u16::try_from(capacite).map_err(|_| REFUSED)?.to_le_bytes());
        let livre = r.envoyer(capacite)?.checked_sub(128).ok_or(REFUSED)?;
        let w = &r.entete.0;
        exiger((60..=capacite).contains(&livre)
            && usize::from(u16::from_le_bytes([w[4], w[5]])) == livre
            && usize::from(u16::from_le_bytes([w[6], w[7]])) == livre
            && r.corps[livre..].iter().all(|v| *v == 0xcc)
            && w[120] <= u8::from(!rx))?;
        Ok(r)
    }

    #[cfg(oem_novanet_ram)]
    fn solder(rx: bool, rang: u64) -> Result<()> {
        Fil::case(4, rx, rang).envoyer()?;
        exiger(Fil::case(4, rx, rang).envoyer() == Err(REFUSED))
    }

    #[cfg(oem_novanet_ram)]
    use ethernet_pci::port::Descripteur;

    #[cfg(oem_novanet_ram)]
    fn preter(p: &mut Port, b: Binding, recus: u64, tx_du: u64) -> Result<(Descripteur, bool)> {
        #[cfg(oem_autonome_ram)]
        exiger(p.disponible_rx_oem(b) == Ok(recus.checked_add(1)))?;
        let rx = p.preter_rx(b).map_err(|_| REFUSED)?;
        let suivant = recus.checked_add(1).ok_or(REFUSED)?;
        exiger(rx.serie == suivant && u64::from(rx.index) == recus%256 && p.en_vol_ram() == [tx_du,1])?;
        let mut pret = Fil::case(1, true, suivant);
        pret.0[3] = rx.longueur;
        pret.0[32..48].copy_from_slice(&rx.octets);
        #[cfg(oem_autonome_ram)]
        exiger(p.disponible_rx_oem(b) == Ok(None) && p.preter_rx(b).is_err()
            && p.en_vol_ram() == [tx_du,1])?;
        pret.envoyer()?;
        // Le témoin d'attente n'est ni un avis ni une complétion.
        exiger(pret.0[120] <= u8::from(cfg!(oem_autonome_ram)))?;
        Ok((rx, pret.0[120] == 1))
    }

    #[cfg(oem_novanet_ram)]
    fn finir_tx(p: &mut Port, b: Binding, alx: bool, tx: &Descripteur, fin: Enveloppe, trame: &[u8]) -> Result<bool> {
        let rang = tx.serie;
        let n = trame.len();
        let w = &fin.entete.0;
        exiger(usize::from(u16::from_le_bytes([w[6], w[7]])) == n && fin.corps[..n] == *trame)?;
        let desc = w[32..48].try_into().unwrap();
        let credit = if alx {
            p.cons_alx(b, u16::try_from(fin.entete.mot(112)).map_err(|_| REFUSED)?, rang)
        } else {
            p.dd_intel(b, tx.index, rang, &desc)
        };
        exiger(credit == Ok(1))?;
        solder(false, rang)?;
        Ok(w[120] == 1)
    }

    #[cfg(oem_novanet_ram)]
    fn livrer_rx(p: &mut Port, b: Binding, rx: &Descripteur, retour: Enveloppe, sortie: &mut [u8; 1514]) -> Result<usize> {
        let suivant = rx.serie;
        let w = &retour.entete.0;
        let k = usize::from(u16::from_le_bytes([w[6], w[7]]));
        let desc = w[32..48].try_into().unwrap();
        exiger(p.recevoir(b, rx.index, suivant, &desc, &retour.corps[..k]) == Ok(Rx::Trame(k)))?;
        sortie[..k].copy_from_slice(&retour.corps[..k]);
        solder(true, suivant)?;
        Ok(k)
    }

    // L'offre d'un paquet permet seulement de poster le prêt. Le pilote
    // exige un avis réel puis récupère chaque case avec son propre rang.
    #[cfg(oem_mixte_ram)]
    fn conjointe(p: &mut Port, b: Binding, alx: bool, tx: &Descripteur,
                 trame: &[u8], recus: u64, sortie: &mut [u8; 1514]) -> Result<usize> {
        let (rx, differe) = preter(p, b, recus, 1)?;
        exiger(!differe && p.en_vol_ram() == [1, 1])?;
        for (sens, rang) in [(false, tx.serie), (true, rx.serie)] {
            if matches!(rang, 257 | 513) {
                exiger(Fil::case(2, sens, rang - 256).envoyer() == Err(REFUSED))?;
                exiger(receive_for(config(9), 0).err() == Some(WOULD_BLOCK))?;
            }
        }
        Fil::case(2, false, tx.serie).envoyer()?;
        verifier_avis(p, b, if alx { 0x18000 } else { 0x81 }, true, true)?;
        exiger(p.en_vol_ram() == [1,1])?;
        exiger(Fil::case(2, false, tx.serie).envoyer() == Err(REFUSED))?;
        exiger(receive_for(config(9), 0).err() == Some(WOULD_BLOCK))?;
        let rx_premier = config(14) == 1;
        let mut n = None;
        for (i, reception) in [rx_premier, !rx_premier].into_iter().enumerate() {
            if reception {
                let fin = consulter(true, rx.serie);
                if config(19) == 2 && matches!(fin, Err(DENIED)) {
                    exiger(i == 1 && Fil::neuf(8, false).envoyer() == Err(DENIED))?;
                    return Err(CANCELLED);
                }
                n = Some(livrer_rx(p, b, &rx, fin?, sortie)?);
            } else {
                let fin = consulter(false, tx.serie)?;
                exiger(!finir_tx(p, b, alx, tx, fin, trame)?)?;
            }
            let du = if i == 1 { [0,0] } else if reception { [1,0] } else { [0,1] };
            exiger(p.en_vol_ram() == du)?;
        }
        exiger(receive_for(config(9), 0).err() == Some(WOULD_BLOCK))?;
        n.ok_or(REFUSED)
    }

    #[cfg(oem_novanet_ram)]
    fn dialogue(p: &mut Port, b: Binding, carte: Carte, profil: Profil, mbits: u16, duplex: bool) -> Result<()> {
        let alx = profil == Profil::AlxB0;
        let mut dernier = [0; ethernet_v1::wire::FRAME];
        let mut n = 0;
        let mut recus = 0u64;
        let mut emis = 0u64;
        let mut soumettre = |rang: u64, proposition: Option<&[u8]>, sortie: &mut [u8; 1514]| -> Result<usize> {
            if let Some(trame) = proposition {
                exiger(emis.checked_add(1) == Some(rang))?;
                let taille = trame.len();
                exiger((60..=dernier.len()).contains(&taille) && rang != 0 && p.en_vol_ram() == [0, 0])?;
                let tx = p.emettre(b, 0, trame, &mut dernier).map_err(|_| REFUSED)?;
                n = taille;
                exiger(tx.serie == rang && u64::from(tx.index) == (rang-1)%256
                    && p.en_vol_ram() == [1, 0] && dernier[..n] == *trame)?;
                let mut offre = Enveloppe::neuve(1, false, rang);
                offre.entete.0[3] = tx.longueur;
                offre.entete.0[32..48].copy_from_slice(&tx.octets);
                offre.corps[..n].copy_from_slice(&dernier[..n]);
                if rang == 1 {
                    offre.entete.0[4..6].copy_from_slice(&2049u16.to_le_bytes());
                    exiger(offre.envoyer(n) == Err(BAD_ARGUMENT))?;
                }
                offre.entete.0[4..6].copy_from_slice(&u16::try_from(n).map_err(|_| REFUSED)?.to_le_bytes());
                if rang == 1 {
                    offre.corps[5] ^= 0x40;
                    exiger(offre.envoyer(n) == Err(REFUSED))?;
                    offre.corps[5] ^= 0x40;
                }
                exiger(offre.envoyer(n)? == 128)?;
                #[cfg(oem_mixte_ram)]
                if offre.entete.0[120] == 1 {
                    let k = conjointe(p, b, alx, &tx, trame, recus, sortie)?;
                    emis = rang;
                    recus = recus.checked_add(1).ok_or(REFUSED)?;
                    return Ok(k);
                }
                let fin = recolter(p, b, alx, false, rang, false);
                #[cfg(oem_mixte_ram)]
                if config(19) == 1 && matches!(fin, Err(REFUSED)) {
                    exiger(receive_for(config(9), 0).err() == Some(WOULD_BLOCK))?;
                    return Err(CANCELLED);
                }
                let fin = fin?;
                let disponible = finir_tx(p, b, alx, &tx, fin, trame)?;
                emis = rang;
                // La disponibilité est seulement une indication. Aucun prêt de
                // réception ne naît d'un silence et aucun avis ne libère de crédit.
                if !disponible {
                    exiger(p.en_vol_ram() == [0,0])?;
                    return Ok(0);
                }
            } else {
                exiger(recus.checked_add(1) == Some(rang))?;
            }
            let (rx, differe) = preter(p, b, recus, 0)?;
            let suivant = rx.serie;
            let retour = recolter(p, b, alx, true, suivant, differe)?;
            let k = livrer_rx(p, b, &rx, retour, sortie)?;
            recus = suivant;
            Ok(k)
        };
        #[cfg(not(oem_autonome_ram))]
        let bilan = super::backend::oem::servir(b, mbits.into(), duplex,
            |r, t, s| soumettre(r, Some(t), s));
        #[cfg(oem_autonome_ram)]
        let bilan = super::backend::oem::servir_autonome(b, mbits.into(), duplex, soumettre);
        #[cfg(oem_mixte_ram)]
        if config(19) != 0 {
            let du = if config(19) == 1 { [1,0] } else { [0,1] };
            return exiger(bilan == Err(CANCELLED) && p.en_vol_ram() == du);
        }
        if config(8) == 25 {
            return exiger(bilan == Err(CANCELLED) && p.en_vol_ram() == [0,1]);
        }
        // La coupure entre fragments ne réécrit pas le bilan des anneaux.
        // Une RX DMA récoltée peut ne jamais avoir été livrée au client.
        if cfg!(oem_autonome_ram) && config(8) == 24 {
            exiger(bilan == Err(CANCELLED))?;
        } else {
            let [tx, rx, _, _] = bilan?;
            exiger(tx == emis && rx == recus)?;
        }
        let (tx, rx) = (emis, recus);
        // Le port doit avoir réellement livré le RX. Même si TX est vierge,
        // le noyau demande séparément l'historique du contrôleur au retrait.
        #[cfg(oem_observe_ram)]
        exiger(rx != 0 && p.en_vol_ram() == [0,0])?;
        #[cfg(not(oem_observe_ram))]
        exiger(tx != 0 && p.en_vol_ram() == [0,0])?;
        if config(8) == 24 {
            refus_apres_solde(carte, profil, &dernier[..n], tx, rx)?;
        }
        exiger(p.retirer(b) == Ok(ethernet_pci::port::Etat::Retire))?;
        let retrait = Fil::neuf(8, false).envoyer();
        // La session est terminée des deux côtés. Un veto de retrait
        // ne doit pas abandonner le client au rendez-vous des bilans.
        #[cfg(oem_observe_ram)]
        if retrait == Err(REFUSED) {
            super::attendre_comparaison();
        }
        retrait?;
        exiger(Fil::neuf(8, false).envoyer() == Err(REVOKED))
    }

    #[cfg(not(oem_novanet_ram))]
    fn variables(p: &mut Port, b: Binding, alx: bool, cas: u64,
                 #[cfg(oem_auto_ram)] carte: Carte) -> Result<()> {
        let tailles: &[usize] = &[5, 115];
        #[cfg(oem_auto_ram)]
        let tailles = if matches!(cas, 24 | 26) { &[5, 115, 115][..] } else { tailles };
        for (i, n) in tailles.iter().copied().enumerate() {
            let seq = i as u16 + 1;
            let rang = u64::from(seq);
            let donnees = core::array::from_fn::<_,115,_>(|j| (j as u8).wrapping_add(seq as u8));
            let message = ipv4::Message {kind: ipv4::Kind::Request, id: 0x2511, seq, data: &donnees[..n]};
            let mut trame = [0; ethernet_v1::wire::FRAME];
            let fil = ipv4::encode_between(&message, &mut trame, [2;6], [4;6], ipv4::LOCAL_IP, ipv4::PEER_IP).ok_or(REFUSED)?;
            // La longueur IPv4 exclut le bourrage Ethernet déjà fait par NovaNet.
            let utile = 14 + usize::from(u16::from_be_bytes([trame[16], trame[17]]));
            exiger(fil == utile.max(60) && trame[utile..fil].iter().all(|v| *v == 0))?;
            #[cfg(oem_auto_ram)]
            if i == 2 {
                let profil = if alx { Profil::AlxB0 } else { Profil::I219Tgp };
                refus_apres_solde(carte, profil, &trame[..utile], 2, 2)?;
                break;
            }
            let mut charge = [0xcc; ethernet_v1::wire::FRAME];
            let tx = p.emettre(b, 0, &trame[..utile], &mut charge).map_err(|_| REFUSED)?;
            exiger(charge[..fil] == trame[..fil] && charge[fil] == 0xcc)?;
            let mut offre = Enveloppe::neuve(1, false, rang);
            offre.entete.0[3] = tx.longueur;
            offre.entete.0[32..48].copy_from_slice(&tx.octets);
            offre.corps[..utile].copy_from_slice(&charge[..utile]);
            if i == 0 {
                offre.entete.0[4..6].copy_from_slice(&2049u16.to_le_bytes());
                exiger(offre.envoyer(utile) == Err(BAD_ARGUMENT))?;
            }
            offre.entete.0[4..6].copy_from_slice(&(utile as u16).to_le_bytes());
            // Le processus d'essai termine lui-même son exécution sans
            // récolter le deuxième TX. Aucun prêt RX fictif au rang 2.
            #[cfg(not(oem_auto_ram))]
            if rang == 2 && matches!(cas, 30..=33) {
                exiger(utile == 157 && offre.envoyer(utile)? == 128)?;
                if cas == 33 {
                    Fil::case(2, false, rang).envoyer()?;
                }
                return Err(125);
            }
            let rx = p.preter_rx(b).map_err(|_| REFUSED)?;
            #[cfg(not(oem_auto_ram))]
            if i == 1 && matches!(cas, 24 | 26 | 28) {
                // Refus avant le deuxième engagement. Le même descripteur est
                // présenté de nouveau après retour du lien à l'état initial.
                exiger(offre.envoyer(utile) == Err(REFUSED))?;
                if cas == 28 {
                    exiger(offre.envoyer(utile) == Err(REVOKED))?;
                    return exiger(Fil::neuf(8, false).envoyer() == Err(REVOKED));
                }
                exiger(offre.envoyer(utile) == Err(REFUSED))?;
                let mut pret = Fil::case(1, true, rang);
                pret.0[3] = rx.longueur;
                pret.0[32..48].copy_from_slice(&rx.octets);
                exiger(pret.envoyer() == Err(REFUSED))?;
                exiger(Fil::case(2, false, rang).envoyer() == Err(REFUSED))?;
                exiger(receive_for(config(9), 0).err() == Some(WOULD_BLOCK))?;
                break;
            }
            exiger(offre.envoyer(utile)? == 128)?;
            Fil::case(2, false, rang).envoyer()?;
            let mut pret = Fil::case(1, true, rang);
            pret.0[3] = rx.longueur;
            pret.0[32..48].copy_from_slice(&rx.octets);
            // Pour la discordance, produire le mauvais RRD seulement après
            // le solde TX : une faute RX ne peut annuler ce solde confirmé.
            if cas != 12 { pret.envoyer()?; }
            for reception in [false, true] {
                if reception {
                    if cas == 12 {
                        pret.envoyer()?;
                        exiger(Fil::case(2, true, rang).envoyer() == Err(REFUSED))?;
                        return exiger(Fil::case(4, true, rang).envoyer().is_err());
                    }
                    Fil::case(2, true, rang).envoyer()?;
                    if cas == 25 {
                        exiger(receive_for(config(9), TIMEOUT).err() == Some(CANCELLED))?;
                        exiger(Fil::case(4, true, rang).envoyer() == Err(DENIED))?;
                        return exiger(Fil::neuf(8, false).envoyer() == Err(DENIED));
                    }
                    if cas == 13 {
                        unsafe { (&*(0x401000 as *const core::sync::atomic::AtomicU64).add(19)).store(1, core::sync::atomic::Ordering::Release) };
                        loop { call(THREAD_YIELD, 0, 0, 0); }
                    }
                }
                recevoir_avis(p, b, alx, reception)?;
                let cap = if reception && cas == 11 { fil - 1 } else { ethernet_v1::wire::FRAME };
                let mut reponse = Enveloppe::neuve(3, reception, rang);
                reponse.entete.0[6..8].copy_from_slice(&(cap as u16).to_le_bytes());
                let retour = reponse.envoyer(cap);
                if reception && cas == 11 {
                    exiger(retour == Err(REFUSED) && reponse.corps.iter().all(|v| *v == 0xcc))?;
                    return exiger(Fil::case(4, true, rang).envoyer().is_err());
                }
                exiger(retour? == 128 + fil)?;
                let entete = &reponse.entete.0;
                let originelle = usize::from(u16::from_le_bytes([entete[4],entete[5]]));
                let livres = usize::from(u16::from_le_bytes([entete[6],entete[7]]));
                exiger(livres == fil && originelle == if reception { fil } else { utile }
                    && reponse.corps[livres..].iter().all(|v| *v == 0xcc))?;
                let desc = entete[32..48].try_into().unwrap();
                if reception {
                    let mut attendu = [0; ethernet_v1::wire::FRAME];
                    let echo = ipv4::Message {kind: ipv4::Kind::Reply, ..message};
                    let longueur = ipv4::encode_between(&echo, &mut attendu, [4;6], [2;6], ipv4::PEER_IP, ipv4::LOCAL_IP).ok_or(REFUSED)?;
                    exiger(longueur == livres && reponse.corps[..livres] == attendu[..livres]
                        && p.recevoir(b, rx.index, rang, &desc, &reponse.corps[..livres]) == Ok(Rx::Trame(livres)))?;
                } else {
                    exiger(reponse.corps[..livres] == charge[..fil])?;
                    let credit = if alx {
                        p.cons_alx(b, u16::try_from(reponse.entete.mot(112)).map_err(|_| REFUSED)?, rang)
                    } else { p.dd_intel(b, tx.index, rang, &desc) };
                    exiger(credit == Ok(1))?;
                }
                Fil::case(4, reception, rang).envoyer()?;
                exiger(Fil::case(4, reception, rang).envoyer() == Err(REFUSED))?;
            }
        }
        #[cfg(oem_auto_ram)]
        exiger(p.retirer(b) == Ok(ethernet_pci::port::Etat::Retire))?;
        let retrait = Fil::neuf(8, false).envoyer();
        exiger(retrait == if cas == 29 { Err(REFUSED) } else { Ok(()) })?;
        exiger(Fil::neuf(8, false).envoyer() == Err(REVOKED))
    }

    fn prolonge(p: &mut Port, b: Binding, alx: bool, cas: u64) -> Result<()> {
        let n = match cas {
            4 | 9 => 2,
            5 => 257,
            6 => 513,
            7 | 8 => 1,
            _ => return Err(REFUSED),
        };
        for rang in 1u64..=n {
            let index = ((rang - 1) % 256) as u8;
            let mut octets = [0x35; 64];
            octets[..6].fill(4);
            octets[6..12].fill(2);
            octets[12..14].copy_from_slice(&[0x88, 0xb5]);
            octets[14..22].copy_from_slice(&rang.to_le_bytes());
            let mut charge = [0; 64];
            let tx = p.emettre(b, 0, &octets, &mut charge).map_err(|_| REFUSED)?;
            exiger(tx.serie == rang && tx.index == index)?;
            let rx = p.preter_rx(b).map_err(|_| REFUSED)?;
            exiger(rx.serie == rang && rx.index == index)?;
            let rx_premier = rang % 2 == 0;
            let ordre = [rx_premier, !rx_premier];
            for (i, &reception) in ordre.iter().enumerate() {
                let d = if reception { &rx } else { &tx };
                deposer(reception, d, &charge)?;
                if i == 0 {
                    Fil::case(2, reception, rang).envoyer()?;
                }
            }
            if rang == 1 {
                let mut perime = Fil::case(2, false, rang);
                perime.0[8] ^= 1;
                exiger(perime.envoyer() == Err(REVOKED))?;
                exiger(Fil::case(2, false, rang).envoyer() == Err(REFUSED))?;
                exiger(Fil::case(2, true, rang).envoyer() == Err(WOULD_BLOCK))?;
                exiger(Fil::case(3, false, rang).envoyer() == Err(WOULD_BLOCK))?;
            }
            for (i, &reception) in ordre.iter().enumerate() {
                if i == 1 {
                    Fil::case(2, reception, rang).envoyer()?;
                }
                if reception && cas == 7 {
                    unsafe {
                        (&*(0x401000 as *const core::sync::atomic::AtomicU64).add(19))
                            .store(1, core::sync::atomic::Ordering::Release)
                    };
                    loop {
                        call(THREAD_YIELD, 0, 0, 0);
                    }
                }
                if reception && cas == 8 {
                    exiger(receive_for(config(9), TIMEOUT).err() == Some(CANCELLED))?;
                    return exiger(Fil::case(3, true, rang).envoyer() == Err(DENIED));
                }
                recevoir_avis(p, b, alx, reception)?;
                let mut fin = Fil::case(3, reception, rang);
                fin.envoyer()?;
                let desc = fin.0[32..48].try_into().unwrap();
                if reception {
                    let mut attendu = octets;
                    attendu[..12].rotate_left(6);
                    attendu[63] = 0x79;
                    if rx_premier {
                        attendu[14..22].copy_from_slice(&(rang - 1).to_le_bytes());
                        attendu[22..30].copy_from_slice(&rang.to_le_bytes());
                    }
                    exiger(
                        fin.0[48..112] == attendu
                            && p.recevoir(b, index, rang, &desc, &attendu) == Ok(Rx::Trame(64)),
                    )?;
                } else {
                    exiger(fin.0[48..112] == octets)?;
                    let rendu = if alx {
                        p.cons_alx(b, u16::try_from(fin.mot(112)).map_err(|_| REFUSED)?, rang)
                    } else {
                        p.dd_intel(b, index, rang, &desc)
                    };
                    exiger(rendu == Ok(1))?;
                }
                Fil::case(4, reception, rang).envoyer()?;
            }
            if matches!(rang, 1 | 257 | 513) {
                exiger(Fil::case(4, true, rang).envoyer() == Err(REFUSED))?;
                if rang > 256 {
                    exiger(Fil::case(2, true, rang - 256).envoyer() == Err(REFUSED))?;
                }
            }
        }
        let resultat = Fil::neuf(8, false).envoyer();
        exiger(resultat == if cas == 9 { Err(REFUSED) } else { Ok(()) })?;
        exiger(Fil::neuf(8, false).envoyer() == Err(REVOKED))
    }
    pub(super) fn executer() -> Result<()> {
        let cs: u16;
        unsafe {
            core::arch::asm!("mov {0:x},cs",out(reg) cs,options(nomem,nostack,preserves_flags))
        }
        exiger(cs & 3 == 3)?;
        while config(0) == 0 {
            call(THREAD_YIELD, 0, 0, 0);
        }
        #[cfg(oem_novanet_ram)]
        if config(0) == 92 {
            #[cfg(not(oem_autonome_ram))]
            let bilan = super::backend::oem::client();
            #[cfg(oem_autonome_ram)]
            let bilan = super::backend::oem::client_autonome();
            #[cfg(oem_mixte_ram)]
            if config(19) != 0 { return exiger(bilan == Err(CANCELLED)); }
            return if config(8) == 25 || (cfg!(oem_autonome_ram) && config(8) == 24) { exiger(bilan == Err(CANCELLED)) } else { bilan.map(|_| ()) };
        }
        if config(0) == 98 {
            exiger(Fil::neuf(2,false).envoyer() == Err(DENIED))?;
            exiger(receive_for(config(2),0).err() == Some(DENIED))?;
            return exiger(receive_for(config(3),0).err() == Some(WOULD_BLOCK));
        }
        if config(0) == 99 {
            return exiger(Fil::neuf(5, false).envoyer() == Err(DENIED));
        }
        exiger(config(0) == 91)?;
        let alx = config(7) == 1;
        let cas = config(8);
        if matches!(cas, 27 | 29) {
            let mut ancienne = Fil::case(2, true, 1);
            ancienne.0[8..16].copy_from_slice(&config(12).to_le_bytes());
            ancienne.0[16..24].copy_from_slice(&config(13).to_le_bytes());
            exiger(value(call(PORTAL, config(10), ancienne.0.as_mut_ptr() as u64, 128)) == Err(DENIED))?;
            exiger(ancienne.envoyer() == Err(REVOKED))?;
            exiger(receive_for(config(11), 0).err() == Some(DENIED))?;
            exiger(receive_for(config(9), 0).err() == Some(WOULD_BLOCK))?;
        }
        let mut boot = [0; 16];
        boot[..8].copy_from_slice(&config(5).to_le_bytes());
        boot[8..].copy_from_slice(&config(6).to_le_bytes());
        let b = Binding {
            boot,
            port: 71,
            owner: config(2),
            incarnation: config(3),
            channel: config(1),
            epoch: config(4),
        };
        let profil = if alx { Profil::AlxB0 } else { Profil::I219Tgp };
        let sens = if alx { Lire } else { DescripteurMixte };
        let carte = Carte {
            tx: Region {
                base: 4096,
                pages: 1,
                sens,
            },
            rx: Region {
                base: 8192,
                pages: 1,
                sens,
            },
            retours: alx.then_some(Region {
                base: 12288,
                pages: 1,
                sens: Ecrire,
            }),
            donnees_tx: Region {
                base: 0x100000,
                pages: 128,
                sens: Lire,
            },
            donnees_rx: Region {
                base: 0x200000,
                pages: 128,
                sens: Ecrire,
            },
        };
        #[cfg(oem_novanet_ram)]
        let mut pilote = {
            let mut p = Port::ouvrir(profil, b, carte, ipv4::LOCAL_MAC, ipv4::PEER_MAC, 0x0800).map_err(|_| REFUSED)?;
            p.reseau_oem(b, super::station_oem::autorise).map_err(|_| REFUSED)?;
            p
        };
        #[cfg(not(oem_novanet_ram))]
        let mut pilote =
            Port::ouvrir(profil, b, carte, [2; 6], [4; 6], if cas >= 10 { 0x0800 } else { 0x88b5 }).map_err(|_| REFUSED)?;
        let mut ancien = Fil::neuf(5, false);
        ancien.0[8] ^= 1;
        exiger(ancien.envoyer() == Err(REVOKED))?;
        let mut lecture = None;
        let prog = pilote.soumettre_anneaux(b, |mots| {
            let mut w = Fil::neuf(5, false);
            for (j, m) in mots.iter().enumerate() {
                let a = 32 + 7 * j;
                w.0[a..a + 2].copy_from_slice(&m.offset.to_le_bytes());
                w.0[a + 2] = m.bits;
                w.0[a + 3..a + 7].copy_from_slice(&m.valeur.to_le_bytes());
            }
            if w.envoyer().is_err() { return false; }
            let image = core::array::from_fn(|i| {
                let j=44+i*4;
                u32::from_le_bytes(w.0[j..j+4].try_into().unwrap())
            });
            lecture = Some((w.mot(32),u32::from_le_bytes(w.0[40..44].try_into().unwrap()),
                ethernet_pci::phy::Instantane(image)));
            true
        });
        prog.map_err(|_| REFUSED)?;
        let (epoque,id,image)=lecture.ok_or(REFUSED)?;
        use ethernet_pci::silicium::Lien;
        #[cfg(oem_auto_ram)]
        let (mbits, duplex) = match pilote.sonder_automatique(b, id, &image) {
            Ok(lien @ Lien::Actif { duplex, .. }) => (lien.vers_etroit().ok_or(REFUSED)?, duplex),
            // Aucun accord : le courtier doit refuser le signal d'absence
            // sur sa propre observation avant tout dépôt de configuration.
            Err(_) if cas == 20 => (0u16, false),
            _ => return Err(REFUSED),
        };
        #[cfg(oem_auto_ram)]
        let epoque = if cas == 16 { epoque.checked_sub(1).ok_or(REFUSED)? } else { epoque };
        #[cfg(not(oem_auto_ram))]
        let resultat=pilote.sonder_initial(b,id,&image);
        #[cfg(not(oem_auto_ram))]
        let (mbits,duplex)=match (resultat,cas) {
            // Le banc demande une proposition favorable malgré le refus
            // local : le courtier doit l'écarter depuis sa propre observation.
            (Err(_),14 | 20 | 23) => (1000,true),
            (Ok(Lien::Actif{mbits:100,duplex:true}),15) => (100,true),
            (Ok(Lien::Actif{mbits:1000,duplex:true}),16) => (100,true),
            (Ok(Lien::Actif{mbits,duplex}),_) => (mbits,duplex),
            _ => return Err(REFUSED),
        };
        #[cfg(not(oem_auto_ram))]
        let mbits = Lien::Actif { mbits, duplex }.vers_etroit().ok_or(REFUSED)?;
        let proposition=|| {
            let mut w=Fil::neuf(6,false);
            w.0[32..40].copy_from_slice(&epoque.to_le_bytes());
            w.0[40..42].copy_from_slice(&mbits.to_le_bytes());
            w.0[42]=u8::from(duplex);
            w.envoyer()
        };
        let reponse=proposition();
        match cas {
            14..=17 | 20 | 23 => return exiger(reponse==Err(REFUSED)),
            18 => return exiger(reponse==Err(BAD_ADDRESS)),
            3 | 19 | 21 | 22 => return exiger(reponse==Err(REVOKED)),
            _ => reponse?,
        }
        // Une seule préparation et décision par incarnation.
        exiger(proposition()==Err(REFUSED))?;
        #[cfg(oem_novanet_ram)]
        {
            exiger(matches!(cas,10|24|25|27) && pilote.preter_rx(b).is_err())?;
            pilote.confirmer_oem(b, pilote.lien).map_err(|_| REFUSED)?;
            exiger(pilote.confirmer_oem(b, pilote.lien).is_err())?;
            return dialogue(&mut pilote, b, carte, profil, mbits, duplex);
        }
        #[cfg(not(oem_novanet_ram))]
        {
        if cas >= 10 {
            return variables(&mut pilote, b, alx, cas, #[cfg(oem_auto_ram)] carte);
        }
        if cas >= 4 {
            return prolonge(&mut pilote, b, alx, cas);
        }
        let mut trame = [0x35; 64];
        trame[..6].fill(4);
        trame[6..12].fill(2);
        trame[12..14].copy_from_slice(&[0x88, 0xb5]);
        let mut charge = [0; 64];
        let tx = pilote
            .emettre(b, 0, &trame, &mut charge)
            .map_err(|_| REFUSED)?;
        let rx = pilote.preter_rx(b).map_err(|_| REFUSED)?;
        for (i, d) in [tx, rx].into_iter().enumerate() {
            let reception = i == 1;
            let mut w = Fil::neuf(1, reception);
            w.0[2] = d.index;
            w.0[3] = d.longueur;
            w.0[24..32].copy_from_slice(&d.serie.to_le_bytes());
            w.0[32..48].copy_from_slice(&d.octets);
            if !reception {
                w.0[48..112].copy_from_slice(&charge);
            }
            w.envoyer()?;
            if reception {
                // Crédit TX restitué tandis que le prêt RX reste inscrit.
                Fil::neuf(4, false).envoyer()?;
                exiger(Fil::neuf(4, false).envoyer() == Err(REFUSED))?;
                if cas == 1 {
                    // Borne lue par le superviseur avant stop_process.
                    unsafe {
                        (&*(0x401000 as *const core::sync::atomic::AtomicU64).add(19))
                            .store(1, core::sync::atomic::Ordering::Release)
                    };
                    loop {
                        call(THREAD_YIELD, 0, 0, 0);
                    }
                }
            }
            let mut avis = Fil::neuf(2, reception);
            avis.envoyer()?;
            let irq = pilote
                .irq(b, u32::try_from(avis.mot(32)).map_err(|_| REFUSED)?)
                .map_err(|_| REFUSED)?;
            exiger((irq.tx, irq.rx) == (!reception, reception))?;
            let mut fin = Fil::neuf(3, reception);
            fin.envoyer()?;
            let desc = fin.0[32..48].try_into().unwrap();
            if reception {
                trame[..12].rotate_left(6);
                trame[63] = 0x79;
                exiger(
                    fin.0[48..112] == trame
                        && pilote.recevoir(b, 0, 1, &desc, &trame) == Ok(Rx::Trame(64)),
                )?;
                Fil::neuf(4, true).envoyer()?;
            } else {
                exiger(fin.0[48..112] == trame)?;
                let rendu = if alx {
                    pilote.cons_alx(b, u16::try_from(fin.mot(112)).map_err(|_| REFUSED)?, 1)
                } else {
                    pilote.dd_intel(b, 0, 1, &desc)
                };
                exiger(rendu == Ok(1))?;
            }
        }
        let fin = Fil::neuf(8, false).envoyer();
        exiger(fin == if cas == 2 { Err(REFUSED) } else { Ok(()) })?;
        exiger(Fil::neuf(8, false).envoyer() == Err(REVOKED))
        }
    }
}

#[cfg(all(bail_ram, oem_ram, oem_novanet_ram, target_arch = "x86_64"))]
fn attendre_comparaison() {
    canal::mark(28, 1);
    while canal::cfg(29) == 0 { call(THREAD_YIELD, 0, 0, 0); }
}

#[cfg(all(bail_ram, oem_ram, target_arch = "x86_64"))]
#[unsafe(no_mangle)]
extern "C" fn run() -> ! {
    let code = invite_oem::executer().err().unwrap_or(OK);
    #[cfg(oem_novanet_ram)]
    if matches!(config(0), 91 | 92) && code == OK {
        attendre_comparaison();
    }
    exit(code)
}

#[cfg(all(bail_ram, not(oem_ram)))]
#[unsafe(no_mangle)]
extern "C" fn run() -> ! {
    #[cfg(net2_ram)]
    if config(0) >= 31 {
        net2::run()
    }
    exit(isole::executer().err().unwrap_or(OK))
}

#[cfg(all(bail_ram, net2_ram))]
#[path = "../../tests/ethernet_pci/net2/mod.rs"]
mod net2;
// Le courtier privé du banc vérifie rôle, génération et ordre à chaque
// fragment. Aucune adresse de périphérique ni capacité déléguée sur le fil.
#[cfg(net3_ram)]
pub(crate) mod relais {
    use super::{portail_ram::PORTAL, runtime::*};
    #[repr(align(8))]
    struct Fil([u8; 128]);
    fn appel(w: &mut [u8; 128]) -> Result<()> {
        let mut f = Fil(*w);
        let n = value(call(PORTAL, config(7), f.0.as_mut_ptr() as u64, 128))?;
        if n != 128 {
            // Les sondes du dialogue de vitesse exigent un vrai REFUSED.
            // Une réponse positive tronquée est une erreur de format.
            #[cfg(vitesses_ram)]
            if (6..=9).contains(&w[0]) {
                return Err(BAD_ARGUMENT);
            }
            return Err(REFUSED);
        }
        *w = f.0;
        Ok(())
    }
    pub fn plan(lot: &[ethernet_pci::registres::Ecriture; 10]) -> bool {
        let mut w = [0; 128];
        w[0] = 5;
        w[8..16].copy_from_slice(&config(2).to_le_bytes());
        for (i, e) in lot.iter().enumerate() {
            let p = 16 + 8 * i;
            w[p..p + 2].copy_from_slice(&e.offset.to_le_bytes());
            w[p + 2] = e.bits;
            w[p + 4..p + 8].copy_from_slice(&e.valeur.to_le_bytes());
        }
        let demande = w;
        if config(0) == 32 {
            let g = config(2);
            let mut ancienne = demande;
            ancienne[8..16].copy_from_slice(&(g - if g == 34 { 1 } else { 2 }).to_le_bytes());
            assert_eq!(appel(&mut ancienne), Err(REFUSED));
            // Mutation du seul dernier mot sur le fil privé du banc NET4.
            #[cfg(net4_ram)]
            if config(8) == 2 && matches!(g, 22 | 23) {
                w[92] ^= 1;
            }
        }
        let resultat = appel(&mut w);
        #[cfg(net4_ram)]
        if config(8) == 2 {
            assert_eq!(resultat, Err(REFUSED));
        }
        resultat.is_ok() && w == demande
    }
    #[cfg(vitesses_ram)]
    use ethernet_pci::{phy, port::Port, silicium::Lien};
    #[cfg(vitesses_ram)]
    use ethernet_v1::Binding;

    // Opérations 6..9 seulement. Le premier dialogue garde ses octets
    // réservés à zéro. En place, 32..40 distingue deux configurations,
    // y compris si leurs vitesses et duplex sont identiques.
    #[cfg(vitesses_ram)]
    fn commande(
        port: u8,
        op: u8,
        bail: u64,
        configuration: u64,
        mode: Option<Lien>,
    ) -> Result<[u8; 128]> {
        let mut w = [0; 128];
        w[0] = op;
        w[1] = port;
        w[8..16].copy_from_slice(&bail.to_le_bytes());
        if let Some(lien) = mode {
            w[16..25].copy_from_slice(&lien.encoder().ok_or(REFUSED)?);
        }
        w[32..40].copy_from_slice(&configuration.to_le_bytes());
        let demande = w;
        appel(&mut w)?;
        let fin = if op == 6 { 31 } else { 25 };
        if w[..16] != demande[..16] || w[fin..] != demande[fin..] {
            return Err(BAD_ARGUMENT);
        }
        Ok(w)
    }

    #[cfg(vitesses_ram)]
    fn offre(w: &[u8; 128]) -> Option<([u16; 3], Lien)> {
        let annonces = [16, 18, 20].map(|i| u16::from_le_bytes([w[i], w[i + 1]]));
        Some((annonces, Lien::decoder(w[22..31].try_into().ok()?)?))
    }

    #[cfg(vitesses_ram)]
    fn lire_mode(w: &[u8; 128]) -> Option<Lien> {
        Lien::decoder(w[16..25].try_into().ok()?)
    }

    #[cfg(vitesses_ram)]
    pub fn negocier(p: &mut Port, b: Binding) -> Result<()> {
        let g = config(2);
        let numero = u8::try_from(b.port).map_err(|_| REFUSED)?;
        if !matches!(numero, 1 | 2) { return Err(REFUSED); }
        let echanger = |op, generation, demande| commande(numero, op, generation, 0, demande);
        // Les refus circulent sur le même PORTAL que l'offre retenue.
        assert_eq!(commande(3 - numero, 6, g, 0, None), Err(REFUSED));
        assert_eq!(echanger(6, g.checked_sub(1).ok_or(REFUSED)?, None), Err(REFUSED));
        assert_eq!(echanger(6, g, None), Err(REFUSED));
        let ([port, support, pair], resolu) = offre(&echanger(6, g, None)?).ok_or(REFUSED)?;
        let preparation = phy::preparer(port, support, pair, resolu).ok_or(REFUSED)?;
        let mode = preparation.lien();
        let Lien::Actif { mbits, duplex } = mode else { return Err(REFUSED) };
        let faux = Lien::Actif { mbits, duplex: !duplex };
        assert_eq!(echanger(7, g, Some(faux)), Err(REFUSED));
        let relu = lire_mode(&echanger(7, g, Some(mode))?).ok_or(REFUSED)?;
        #[cfg(not(renegociation_ram))]
        let controle = p.lier_ram_auto(b, &preparation, port, support, pair, resolu, relu)
            .map_err(|_| REFUSED)?;
        #[cfg(renegociation_ram)]
        let controle = preparation.confirmer(port, support, pair, resolu, relu).ok_or(REFUSED)?;
        assert_eq!(echanger(8, g, Some(faux)), Err(REFUSED));
        if lire_mode(&echanger(8, g, Some(controle))?) != Some(controle) {
            return Err(REFUSED);
        }
        assert_eq!(echanger(8, g, Some(controle)), Err(REFUSED));
        if lire_mode(&echanger(9, g, Some(controle))?) != Some(controle) {
            return Err(REFUSED);
        }
        #[cfg(renegociation_ram)]
        p.lier_ram_auto(b, &preparation, port, support, pair, resolu, relu)
            .map_err(|_| REFUSED)?;
        Ok(())
    }

    #[cfg(renegociation_ram)]
    pub fn renegocier(p: &mut Port, b: Binding) -> Result<()> {
        let g = config(2);
        let numero = u8::try_from(b.port).map_err(|_| REFUSED)?;
        if !matches!(numero, 1 | 2) || b.incarnation != g {
            return Err(REFUSED);
        }
        let echanger = |op, c, mode| commande(numero, op, g, c, mode);
        p.renegocier_ram(
            b,
            |c| offre(&echanger(6, c, None).ok()?),
            |c, mode| lire_mode(&echanger(7, c, Some(mode)).ok()?),
            |c, mode| {
                let Lien::Actif { mbits, duplex } = mode else { return None };
                let faux = Lien::Actif { mbits, duplex: !duplex };
                assert_eq!(echanger(8, c.checked_sub(1)?, Some(mode)), Err(REFUSED));
                assert_eq!(echanger(8, c, Some(faux)), Err(REFUSED));
                if lire_mode(&echanger(8, c, Some(mode)).ok()?)? != mode {
                    return None;
                }
                assert_eq!(echanger(8, c, Some(mode)), Err(REFUSED));
                let retour = echanger(9, c, Some(mode)).ok()?;
                let generation = u64::from_le_bytes(retour[32..40].try_into().ok()?);
                Some((generation, lire_mode(&retour)?))
            },
        )
        .map_err(|_| REFUSED)
    }

    #[cfg(renegociation_ram)]
    pub fn transition_occupee(p: &mut Port, b: Binding) {
        let etat = (p.generation_ram(), p.mode_ram(), p.en_vol_ram());
        assert!(etat.0 > 0 && etat.1.is_some() && etat.2 != [0, 0]);
        assert_eq!(
            p.renegocier_ram(b, |_| panic!(), |_, _| panic!(), |_, _| panic!()),
            Err(ethernet_pci::silicium::Erreur::Etat)
        );
        let port = u8::try_from(b.port).unwrap();
        assert_eq!(
            commande(port, 6, config(2), etat.0.checked_add(1).unwrap(), None),
            Err(REFUSED)
        );
        assert_eq!((p.generation_ram(), p.mode_ram(), p.en_vol_ram()), etat);
    }
    pub fn ancien() -> Result<()> {
        let mut w = [0; 128];
        w[0] = 34;
        w[8..16].copy_from_slice(&(config(2) - 1).to_le_bytes());
        appel(&mut w)
    }
    // n désigne la longueur Ethernet, y compris pour un acquittement
    // sans charge. Les fragments sont exactement les 80 octets disponibles.
    fn transferer(
        generation: u64,
        op: u8,
        serie: u64,
        n: usize,
        d: [u8; 16],
        src: &[u8],
        dst: &mut [u8],
    ) -> Result<[u8; 16]> {
        let lecture = matches!(op, 22 | 24 | 26 | 28);
        let charge = matches!(op, 20 | 21 | 22 | 27 | 28 | 29);
        if n > 1514
            || (charge
                && if lecture {
                    dst.len() != n
                } else {
                    src.len() != n
                })
        {
            return Err(REFUSED);
        }
        let mut i = 0;
        let mut retour = None;
        loop {
            let fin = if charge { (i + 80).min(n) } else { 0 };
            let mut w = [0; 128];
            w[0] = op;
            w[8..16].copy_from_slice(&generation.to_le_bytes());
            w[16..24].copy_from_slice(&serie.to_le_bytes());
            w[24..26].copy_from_slice(&(n as u16).to_le_bytes());
            w[26..28].copy_from_slice(&(i as u16).to_le_bytes());
            w[32..48].copy_from_slice(&d);
            if charge && !lecture {
                w[48..48 + fin - i].copy_from_slice(&src[i..fin])
            }
            let demande = w;
            appel(&mut w)?;
            if w[..32] != demande[..32]
                || w[48 + fin - i..] != demande[48 + fin - i..]
                || (!lecture && w != demande)
            {
                return Err(REFUSED);
            }
            let r: [u8; 16] = w[32..48].try_into().unwrap();
            if *retour.get_or_insert(r) != r {
                return Err(REFUSED);
            }
            if charge && lecture {
                dst[i..fin].copy_from_slice(&w[48..48 + fin - i])
            }
            if !charge || fin == n {
                return Ok(r);
            }
            i = fin;
        }
    }
    pub fn donner(op: u8, s: u64, n: usize, d: [u8; 16], f: &[u8]) -> Result<()> {
        transferer(config(2), op, s, n, d, f, &mut []).map(|_| ())
    }
    pub fn lire(op: u8, s: u64, n: usize, f: &mut [u8]) -> [u8; 16] {
        transferer(config(2), op, s, n, [0; 16], &[], f).unwrap()
    }
    // Contre-épreuve privée du pair. Seule la génération du message change.
    // La capacité reste celle du processus appelant et n'est jamais transférée.
    #[cfg(net4_ram)]
    pub fn tardif(g: u64, op: u8, s: u64, n: usize, d: [u8; 16], f: &[u8]) -> Result<()> {
        assert!(g < config(2) && matches!(op, 23 | 27));
        transferer(g, op, s, n, d, f, &mut []).map(|_| ())
    }
    pub fn ordre(op: u8, s: u64) {
        donner(op, s, 0, [0; 16], &[]).unwrap()
    }
}
