mod modele;
mod support;
use ethernet_pci::{
    domaine::Sens,
    port::Etat,
    registres,
    selection::{Famille, Profil, Selection, choisir},
    silicium::{self, Erreur, Lien, Rx},
};
use support::*;
const PROFILS: [Profil; 3] = [Profil::AlxB0, Profil::I219Tgp, Profil::I82574L];

#[test]
fn remise_et_retrait_lies_au_bail() {
    use ethernet_pci::variante::confirmer_repos;
    let b = bail();
    for p in [Profil::AlxB0, Profil::I219Tgp] {
        for retrait in [false, true] {
            let alx = p == Profil::AlxB0;
            let mut r = [0u8; 100];
            r[..4].copy_from_slice(&[1, retrait as u8, 0, if alx { 1 } else { 2 }]);
            r[4..20].copy_from_slice(&b.boot);
            for (o, v) in r[20..60].chunks_exact_mut(8).zip([
                b.port,
                b.owner,
                b.channel,
                b.incarnation,
                b.epoch,
            ]) {
                o.copy_from_slice(&v.to_le_bytes());
            }
            r[60] = 2;
            r[62] = if retrait { 127 } else { 191 };
            r[65] = 1;
            if !alx {
                r[92] = 32;
                r[97] = 16;
            }
            let stable = |a: &[u8; 100]| {
                let mut second = *a;
                second[2] = 1;
                confirmer_repos(p, b, 256, retrait, [a, &second])
            };
            assert!(stable(&r).is_ok());
            assert!(confirmer_repos(p, b, 256, retrait, [&r, &r]).is_err());
            assert!(confirmer_repos(p, b, 256, retrait, [&r, &[]]).is_err());
            for (off, bit) in [
                (1, 1),
                (3, 1),
                (4, 1),
                (28, 1),
                (52, 1),
                (60, 4),
                (62, 16),
                (62, 32),
                (62, 64),
                (65, 1),
                (68, 1),
                if alx { (75, 128) } else { (72, 2) },
                if alx { (76, 32) } else { (76, 2) },
                if alx { (84, 1) } else { (89, 1) },
                if alx { (80, 1) } else { (92, 32) },
            ] {
                let mut mauvais = r;
                mauvais[off] ^= bit;
                assert!(stable(&mauvais).is_err(), "{off}");
            }
        }
    }
}

#[test]
fn identites_et_variantes() {
    let mut reconnus = 0;
    let mut profils = 0;
    for v in [0x1969, 0x8086] {
        for d in 0..=u16::MAX {
            let ref_id = choisir(0x020000, v, d, 0xff);
            if matches!(ref_id, Selection::Reference(_)) {
                reconnus += 1;
            }
            for r in [0, 0x10, 0x20] {
                if let Selection::Modele(p) = choisir(0x020000, v, d, r) {
                    assert_eq!(ref_id, Selection::Reference(p.famille()));
                    profils += 1;
                }
            }
        }
    }
    assert_eq!((reconnus, profils), (120, 10));
    assert_eq!(choisir(0x028000, 0x8086, 0x15fc, 0x20), Selection::Inconnue);
    assert_eq!(
        choisir(0x020000, 0x8086, 0x10d3, 1),
        Selection::Reference(Famille::E1000e)
    );
    assert_eq!(
        choisir(0x020000, 0x1969, 0xe0a1, 0x10),
        Selection::Modele(Profil::AlxB0)
    );
    assert_eq!(
        choisir(0x020000, 0x8086, 0x15fc, 0x20),
        Selection::Modele(Profil::I219Tgp)
    );
}

#[test]
fn registres_station_phy_et_irq() {
    for p in PROFILS {
        let alx = p == Profil::AlxB0;
        let (lo, hi) = if alx {
            (0x23456789, 0x0211)
        } else {
            (0x45231102, 0x80008967)
        };
        assert_eq!(
            silicium::station(p, lo, hi).unwrap(),
            [2, 0x11, 0x23, 0x45, 0x67, 0x89]
        );
        assert!(silicium::station(p, 0, 0).is_err());
        assert_eq!(silicium::lien(p, [4, 0], 0).unwrap(), Lien::Coupe);
        assert_eq!(silicium::lien(p, [0, 4], 0).unwrap(), Lien::Negociation);
        assert!(silicium::lien(p, [0xffff, 0xffff], u32::MAX).is_err());
        for (i, mbits) in [10, 100, 1000].into_iter().enumerate() {
            for duplex in [false, true] {
                let stat = if alx {
                    0x800 | ((i as u32) << 14) | ((duplex as u32) << 13)
                } else {
                    2 | ((i as u32) << 6) | duplex as u32
                };
                assert_eq!(
                    silicium::lien(p, [0, 0x24], stat),
                    if mbits == 1000 && !duplex {
                        Err(Erreur::Etat)
                    } else {
                        Ok(Lien::Actif { mbits, duplex })
                    }
                );
            }
        }
        let mut d = port(p);
        d.irq(bail(), if alx { 0x1000 } else { 4 }).unwrap();
        assert_eq!(d.lien, Lien::Negociation);
        assert_eq!(
            d.irq(bail(), if alx { 1 << 10 } else { 0x40 }),
            Err(Erreur::Quarantaine)
        );
        assert_eq!(d.etat, Etat::Quarantaine);
    }
    assert_eq!(
        registres::relancer_negociation(0x1000, 0x01e1, 0x200),
        Ok(0x1200)
    );
    for cmd in [0x8000, 0x4000, 0x0800, 0x0400, 0x0080, 0xffff] {
        assert!(registres::relancer_negociation(cmd, 0x01e1, 0x200).is_err());
    }
    assert!(registres::relancer_negociation(0, 1, 0).is_err());
    assert!(registres::relancer_negociation(0x1000, 1, 0x100).is_err());
}

fn echanger(p: Profil) {
    let intel = p != Profil::AlxB0;
    let mut bus = modele::Bus::nouveau(intel);
    let mut nic = modele::Nic::nouveau(intel);
    let mut port = port_neuf(p);
    for i in 0..10 {
        let w = port.configuration_anneaux(bail(), i).unwrap().unwrap();
        nic.ecrire(w.offset, w.bits, w.valeur);
    }
    assert!(port.configuration_anneaux(bail(), 10).unwrap().is_none());
    assert!(nic.bases_valides());
    assert!(!bus.dma(0x100000, 1, 1));
    bus.bme = true;
    assert!(!bus.dma(0x100000, 1, 2) && !bus.dma(0x200000, 1, 1));
    assert!(!bus.dma(0x180000 - 1, 2, 1));
    assert!(!bus.dma(0x345000, 1, 2));
    assert_eq!(bus.dma(0x1000, 1, 2), intel);
    port.lien(bail(), [0, 0x24], if intel { 0x83 } else { 0xa800 })
        .unwrap();
    let mut buf = [0xac; 1514];
    for seq in 0..520u16 {
        let index = seq as u8;
        let tx = trame(true, [14, 60, 512, 1514][usize::from(seq) % 4], seq);
        let desc = port.emettre(bail(), index % 8, &tx, &mut buf).unwrap();
        assert_eq!(desc.index, index);
        bus.cpu(
            0x10_0000 + u64::from(index) * 2048,
            &buf[..tx.len().max(60)],
        );
        bus.cpu(0x1000 + 16 * u64::from(index), &desc.octets);
        let w = registres::producteur(p, true, index);
        nic.ecrire(w.offset, w.bits, w.valeur);
        let wire = nic.transmettre(&mut bus);
        assert_eq!(&wire[..tx.len()], tx);
        assert!(wire[tx.len()..].iter().all(|&b| b == 0));
        let c = if intel {
            let snap = bus.copie(0x1000 + 16 * u64::from(index), 16);
            port.dd_intel(bail(), index, desc.serie, &snap.try_into().unwrap())
                .unwrap()
        } else {
            port.cons_alx(bail(), u16::from(index.wrapping_add(1)), desc.serie)
                .unwrap()
        };
        assert_eq!(c, 1 << (index % 8));
        let rx = port.preter_rx(bail()).unwrap();
        let stride = if intel { 16 } else { 8 };
        assert_eq!(rx.longueur, stride);
        bus.cpu(
            0x2000 + u64::from(stride) * u64::from(index),
            &rx.octets[..stride as usize],
        );
        let w = registres::producteur(p, false, index);
        nic.ecrire(w.offset, w.bits, w.valeur);
        let input = trame(false, if seq % 2 == 0 { 60 } else { 1514 }, seq);
        let rrd = nic.injecter(&mut bus, &input);
        let tr = bus.copie(0x20_0000 + 2048 * u64::from(index), input.len());
        assert_eq!(tr, input);
        assert_eq!(
            port.recevoir(bail(), index, rx.serie, &rrd, &tr),
            Ok(Rx::Trame(input.len()))
        );
        let irq = port.irq(bail(), nic.icr()).unwrap();
        assert!(irq.tx && irq.rx);
        if let Some(val) = irq.acquitter {
            nic.ecrire(0x1600, 32, val);
        }
        assert_eq!(nic.cause, 0);
    }
    assert_eq!(nic.acquits, 520);
    assert_eq!(port.retirer(bail()), Ok(Etat::Retire));
    assert!(bus.retirer(true, true));
    assert!(!bus.dma(0x100000, 1, 1));
    assert_eq!(bus.interne, [0xd6; 512]);
}
#[test]
fn alx_b0_520_tx_rx() {
    echanger(Profil::AlxB0);
}
#[test]
fn intel_tgp_520_tx_rx() {
    echanger(Profil::I219Tgp);
}
#[test]
fn intel_82574_520_tx_rx() {
    echanger(Profil::I82574L);
}

#[test]
fn mappings_errones_et_saturation() {
    for p in PROFILS {
        let m = carte(p);
        for n in 0..7 {
            let mut k = m;
            match n {
                0 => k.rx.base = k.tx.base,
                1 => k.donnees_rx.sens = Sens::DescripteurMixte,
                2 => k.donnees_tx.base = u64::MAX - 4095,
                3 => k.donnees_tx.pages -= 1,
                4 => k.tx.base += 1,
                5 => {
                    k.retours = if k.retours.is_some() {
                        None
                    } else {
                        Some(k.rx)
                    }
                }
                _ => k.rx.sens = Sens::Ecrire,
            }
            assert_eq!(k.verifier(p), Err(Erreur::Dma));
        }
        let mut d = port(p);
        let f = trame(true, 60, 1);
        let mut tmp = [0; 60];
        assert_eq!(d.emettre(bail(), 0, &f, &mut tmp), Err(Erreur::Etat));
        d.lien(
            bail(),
            [0x24; 2],
            if p == Profil::AlxB0 { 0xa800 } else { 0x83 },
        )
        .unwrap();
        let mut autre = bail();
        autre.incarnation += 1;
        assert_eq!(d.emettre(autre, 1, &f, &mut tmp), Err(Erreur::Liaison));
        let mut faux = f.clone();
        faux[0] = 0xff;
        assert_eq!(d.emettre(bail(), 0, &faux, &mut tmp), Err(Erreur::Filtre));
        for n in 0..8 {
            d.emettre(bail(), n, &f, &mut tmp).unwrap();
        }
        assert_eq!(d.emettre(bail(), 0, &f, &mut tmp), Err(Erreur::Plein));
        for _ in 0..255 {
            d.preter_rx(bail()).unwrap();
        }
        assert_eq!(d.preter_rx(bail()), Err(Erreur::Plein));
        assert_eq!(d.retirer(bail()), Ok(Etat::Quarantaine));
        assert_eq!(d.preter_rx(bail()), Err(Erreur::Etat));
    }
}

#[test]
fn erreurs_rx_retrait_et_perte_de_recu() {
    for p in PROFILS {
        let intel = p != Profil::AlxB0;
        let mut d = port(p);
        d.preter_rx(bail()).unwrap();
        let mut desc = [0u8; 16];
        let tr = trame(false, 60, 0);
        assert_eq!(d.recevoir(bail(), 0, 1, &desc, &tr), Ok(Rx::Attente));
        if intel {
            desc[8] = 3;
            desc[11] = 1;
            desc[12] = 60;
        } else {
            desc[2] = 1;
            desc[12] = 64;
            desc[15] = 0x81;
        }
        assert_eq!(d.recevoir(bail(), 0, 1, &desc, &tr), Ok(Rx::Rejet));
        d.preter_rx(bail()).unwrap();
        assert_eq!(
            d.recevoir(bail(), 0, 1, &desc, &tr),
            Err(Erreur::Quarantaine)
        );
        let mut b = modele::Bus::nouveau(intel);
        b.bme = true;
        b.en_vol = 1;
        assert!(!b.retirer(true, true));
        assert_eq!(b.quarantaine, if intel { 258 } else { 259 });
        b.en_vol = 0;
        assert!(!b.retirer(false, true));
        assert!(!b.retirer(true, false));
        assert!(b.retirer(true, true));
        assert_eq!(b.interne, [0xd6; 512]);
    }
}

#[test]
fn refus_rejeu_apres_un_tour_et_writeback_etranger() {
    for p in PROFILS {
        let mut d = port(p);
        d.lien(
            bail(),
            [0x24; 2],
            if p == Profil::AlxB0 { 0xa800 } else { 0x83 },
        )
        .unwrap();
        let data = trame(true, 60, 7);
        let mut b = [0; 60];
        for i in 0..=256u64 {
            let tx = d.emettre(bail(), 0, &data, &mut b).unwrap();
            let mut wb = tx.octets;
            wb[12] = 1;
            let serie = if i == 256 { 1 } else { i + 1 };
            let r = if p == Profil::AlxB0 {
                d.cons_alx(bail(), u16::from(tx.index.wrapping_add(1)), serie)
            } else {
                d.dd_intel(bail(), tx.index, serie, &wb)
            };
            if i == 256 {
                assert_eq!(r, Err(Erreur::Quarantaine));
            } else {
                assert_eq!(r, Ok(1));
            }
        }
    }
    let mut d = port(Profil::I219Tgp);
    d.lien(bail(), [0x24; 2], 0x83).unwrap();
    let mut tmp = [0; 60];
    let mut wb = d
        .emettre(bail(), 1, &trame(true, 60, 1), &mut tmp)
        .unwrap()
        .octets;
    wb[12] = 1;
    wb[0] ^= 16;
    assert_eq!(d.dd_intel(bail(), 0, 1, &wb), Err(Erreur::Quarantaine));
    assert!(!silicium::interruption(Profil::I82574L, 2).unwrap().tx);
}

#[test]
fn revision_propriete_phy_errata_et_repos() {
    use ethernet_pci::variante::{Observations, Route, examiner, repos_avant_reset};
    let instantane = |profil| Observations {
        bar0_octets: 0x20000,
        commande_pci: 2,
        route: Route::MsiRemappe,
        proprietaire_phy: true,
        phy_attendu: 0x12345001,
        phy_lu: [0x12345001; 2],
        extcnf_ctrl: 0x20,
        fflt_dbg: 0x1000,
        transition: match profil {
            Profil::AlxB0 => Some([0x402, 2]),
            Profil::I219Tgp => Some([0, 0x20]),
            Profil::I82574L => None,
        },
    };
    for p in PROFILS {
        assert_eq!(examiner(p, &instantane(p)), Ok(()));
        for cause in 0..7 {
            let mut s = instantane(p);
            match cause {
                0 => s.phy_lu[1] ^= 1,
                1 => s.commande_pci |= 4,
                2 => s.bar0_octets = 0x1000,
                3 => s.proprietaire_phy = false,
                4 => s.route = Route::MsixRemappe,
                5 => s.commande_pci |= 1,
                _ => {
                    s.phy_lu = [u32::MAX; 2];
                    s.phy_attendu = u32::MAX;
                }
            }
            assert!(examiner(p, &s).is_err());
        }
    }
    let mut s = instantane(Profil::I219Tgp);
    s.commande_pci |= 0x400;
    assert!(examiner(Profil::AlxB0, &s).is_err());
    assert!(examiner(Profil::I219Tgp, &s).is_ok());
    s.route = Route::IntxExclusive;
    assert!(examiner(Profil::I219Tgp, &s).is_err());
    for (flag, dbg) in [(0, 0x1000), (0x20, 0), (u32::MAX, u32::MAX)] {
        let mut s = instantane(Profil::I219Tgp);
        s.extcnf_ctrl = flag;
        s.fflt_dbg = dbg;
        assert!(examiner(Profil::I219Tgp, &s).is_err());
    }
    for (p, transition) in [
        (Profil::I219Tgp, None),
        (Profil::I219Tgp, Some([0x20, 0x20])),
        (Profil::I219Tgp, Some([0x80, 0x20])),
        (Profil::AlxB0, None),
        (Profil::AlxB0, Some([2, 2])),
        (Profil::AlxB0, Some([0x406, 2])),
        (Profil::AlxB0, Some([0x10002, 2])),
    ] {
        let mut s = instantane(p);
        s.transition = transition;
        assert!(examiner(p, &s).is_err());
    }
    for p in PROFILS {
        assert!(repos_avant_reset(p, u32::MAX, None).is_err());
        assert!(repos_avant_reset(p, if p == Profil::AlxB0 { 1 } else { 0x80000 }, None).is_err());
        assert!(repos_avant_reset(p, 0, (p == Profil::I219Tgp).then_some(0)).is_ok());
    }
    assert!(repos_avant_reset(Profil::I219Tgp, 0, None).is_err());
    assert!(repos_avant_reset(Profil::I219Tgp, 0, Some(0x100)).is_err());
}

#[test]
fn programmation_unique_et_sens_des_commandes_mac() {
    for p in PROFILS {
        let mut d = port_neuf(p);
        assert!(d.preter_rx(bail()).is_err());
        assert!(d.configuration_anneaux(bail(), 1).is_err());
        for i in 0..10 {
            assert!(d.configuration_anneaux(bail(), i).unwrap().is_some());
        }
        assert!(d.configuration_anneaux(bail(), 10).unwrap().is_none());
        assert!(d.configuration_anneaux(bail(), 0).is_err());
        assert!(registres::moteurs(p, Lien::Negociation, 0).is_err());
        for mbits in [10, 100, 1000] {
            for duplex in [false, true] {
                for i in 0..4 {
                    let proposition = registres::moteurs(p, Lien::Actif { mbits, duplex }, i);
                    if mbits == 1000 && !duplex {
                        assert_eq!(proposition, Err(Erreur::Etat));
                        continue;
                    }
                    let w = proposition.unwrap().unwrap();
                    assert_eq!(w.bits & !w.masque, 0);
                    if p == Profil::AlxB0 && w.offset == 0x1480 {
                        assert_eq!(w.bits & 0x06008000, 0);
                        assert_eq!((w.bits >> 20) & 3, if mbits == 1000 { 2 } else { 1 });
                        assert_eq!((w.bits >> 5) & 1, u32::from(duplex));
                    }
                }
            }
        }
        for i in 0..(if p == Profil::AlxB0 { 4 } else { 3 }) {
            let w = registres::arret(p, i).unwrap();
            assert!(w.bits == 0 || (w.offset == 0xd8 && w.bits == u32::MAX));
        }
    }
}

#[test]
fn commandes_mdio_clauses_et_adresses_par_profil() {
    use ethernet_pci::phy;
    for (p, bar, base, relance) in [
        (Profil::AlxB0, 0x1414, 0x07a0_0000, 0x0780_1200),
        (Profil::I219Tgp, 0x0020, 0x0840_0000, 0x0440_1200),
        (Profil::I82574L, 0x0020, 0x0820_0000, 0x0420_1200),
    ] {
        let v = phy::lire_annonce(p);
        assert_eq!(
            (v.bar, v.commandes),
            (bar, [base, base | 0x40000, base | 0x90000])
        );
        assert_eq!(phy::relancer(p, 0x1000, 0x1e1, 0x200), Ok(relance));
        assert!(phy::relancer(p, 0x9000, 0x1e1, 0x200).is_err());
    }
}
#[test]
fn retour_mdio_lie_au_phy_a_la_commande_et_au_registre() {
    use ethernet_pci::{phy, selection::Profil};
    for (p, cmd, occupe, pret) in [
        (Profil::AlxB0, 0x0724_0000, 1 << 27, 0),
        (Profil::I219Tgp, 0x0844_0000, 0, 1 << 28),
        (Profil::I82574L, 0x0824_0000, 0, 1 << 28),
    ] {
        assert_eq!(phy::donnee_lue(p, 4, cmd | occupe | 7), Ok(None));
        assert_eq!(phy::donnee_lue(p, 4, cmd | pret | 7), Ok(Some(7)));
        assert!(phy::donnee_lue(p, 3, cmd | pret | 7).is_err());
        assert!(phy::donnee_lue(p, 32, cmd | pret | 7).is_err());
        assert!(phy::donnee_lue(p, 4, cmd | pret | (1 << 30)).is_err());
        assert!(phy::donnee_lue(p, 4, u32::MAX).is_err());
    }
}

#[test]
fn production_double_privee_et_perte_de_preuve() {
    use core::cell::Cell;
    use ethernet_pci::producteur::*;
    // Retirer une observation à chaque frontière du vrai producteur,
    // y compris le dernier contrôle de l'incarnation avant restitution.
    struct Coupure(SourceTest, Cell<usize>, usize);
    impl Coupure {
        fn suivant(&self) -> bool {
            let i = self.1.get();
            self.1.set(i + 1);
            i != self.2
        }
    }
    impl Source for Coupure {
        fn sequence(&self,b:Bail)->Option<u64>{
            if self.suivant(){self.0.sequence(b)} else {None}
        }
        fn courant(&self) -> Option<Bail> {
            let mut b = self.0.courant()?;
            if !self.suivant() {
                b.ids[3] += 1;
            }
            Some(b)
        }
        fn constate(&self, b: Bail, p: Preuve) -> bool {
            self.suivant() && self.0.constate(b, p)
        }
        fn commande(&self) -> Option<u16> {
            self.suivant().then_some(2)
        }
        fn registre(&self, o: u32) -> Option<u32> {
            if self.suivant() {
                self.0.registre(o)
            } else {
                Some(u32::MAX)
            }
        }
        fn identite_phy(&self) -> Option<u32> {
            self.suivant().then_some(self.0.0.phy)
        }
        fn anneaux_pch(&self) -> Option<u16> {
            self.suivant().then_some(0)
        }
        fn transition(&self, b: Bail) -> Option<[u32; 2]> {
            if self.suivant() {
                self.0.transition(b)
            } else {
                Some([0, u32::MAX])
            }
        }
    }
    struct SourceTest(Bail, Option<Preuve>, Cell<usize>, usize);
    impl Source for SourceTest {
        fn sequence(&self,b:Bail)->Option<u64>{
            if b!=self.0 {return None;}
            // Les deux paires de relevés peuvent être identiques malgré
            // un retrait puis une réattribution entre repos et route.
            Some(match self.3 {
                1001=>0,1002=>3,1003 if self.2.get()>=10=>4,1005=>4,1006=>6,_=>2
            })
        }
        fn courant(&self) -> Option<Bail> {
            Some(self.0)
        }
        fn constate(&self, b: Bail, p: Preuve) -> bool {
            b == self.0 && self.1 != Some(p)
        }
        fn commande(&self) -> Option<u16> {
            Some(2)
        }
        fn identite_phy(&self) -> Option<u32> {
            Some(self.0.phy)
        }
        fn anneaux_pch(&self) -> Option<u16> {
            Some(0)
        }
        fn transition(&self, _: Bail) -> Option<[u32; 2]> {
            if self.3 == 1004 {
                return Some(if self.0.profil == Variante::Alx { [2,2] } else { [32,32] });
            }
            Some(if self.0.profil == Variante::Alx {
                [0x402, 2]
            } else {
                [0, 32]
            })
        }
        fn registre(&self, o: u32) -> Option<u32> {
            let i = self.2.get();
            self.2.set(i + 1);
            if i == self.3 {
                return None;
            }
            match (self.0.profil, o) {
                (Variante::Alx, 0x1604 | 0x15a0 | 0x1590 | 0x1480 | 0x1410)
                | (Variante::Tgp, 0xd0 | 0x100 | 0x400 | 8 | 0x5b54 | 0x5820) => Some(0),
                (Variante::Tgp, 0xf00) => Some(32),
                (Variante::Tgp, 0x5f04) => Some(4096),
                _ => None,
            }
        }
    }
    let b = bail();
    for (profil, p, n) in [
        (Variante::Alx, Profil::AlxB0, 5),
        (Variante::Tgp, Profil::I219Tgp, 6),
    ] {
        let x = Bail {
            boot: [
                u64::from_le_bytes(b.boot[..8].try_into().unwrap()),
                u64::from_le_bytes(b.boot[8..].try_into().unwrap()),
            ],
            ids: [b.port, b.owner, b.channel, b.incarnation, b.epoch],
            profil,
            phy: 0x12345001,
            taille: 0x20000,
        };
        let s = |p, i| SourceTest(x, p, Cell::new(0), i);
        for chemin in 0..4 {
            let produire = |src: &Coupure| {
                if chemin == 3 {
                    remise(src, x).is_some()
                } else if chemin == 2 {
                    entree_msi(src, x).is_some()
                } else {
                    repos(src, x, chemin == 1).is_some()
                }
            };
            let temoins = Coupure(s(None, 99), Cell::new(0), usize::MAX);
            assert!(produire(&temoins));
            let total = temoins.1.get();
            assert!(total > 2 * n);
            for i in 0..total {
                assert!(
                    !produire(&Coupure(s(None, 99), Cell::new(0), i)),
                    "chemin {chemin}, observation {i}"
                );
            }
        }
        // Même bail et mêmes octets après perte de garde. Les phases
        // sont linéaires, avec contrôle final distinct de la voie IPC.
        let debut=||Suivi::ouvrir(&s(None,999),x).unwrap().0;
        let premier=||debut().passage(&s(None,999),false,0).unwrap().0;
        let pret=||premier().passage(&s(None,999),false,1).unwrap().0;
        let actif=||pret().engager(&s(None,999)).unwrap();
        let retrait=||actif().passage(&s(None,1005),true,0).unwrap().0;
        let fin=||retrait().passage(&s(None,1005),true,1).unwrap().0;
        assert!(debut().engager(&s(None,999)).is_none());
        assert!(debut().passage(&s(None,999),false,1).is_none());
        assert!(premier().passage(&s(None,999),false,0).is_none());
        assert!(premier().passage(&s(None,1005),false,1).is_none());
        assert!(premier().passage(&s(Some(Preuve::Pages),999),false,1).is_none());
        assert!(pret().engager(&s(None,1005)).is_none());
        assert!(actif().passage(&s(None,999),true,0).is_none());
        assert!(retrait().passage(&s(None,1006),true,1).is_none());
        assert!(retrait().passage(&s(Some(Preuve::Purge),1005),true,1).is_none());
        assert!(fin().passage(&s(None,1005),true,1).is_none());
        assert_eq!(actif().terminer(&s(None,1005),Some(0),true,false),Bilan::Quarantaine);
        for (solde,revoque,doute,garde) in [(None,true,false,1005),(Some(1),true,false,1005),
            (Some(0),false,false,1005),(Some(0),true,true,1005),(Some(0),true,false,1006)] {
            assert_eq!(fin().terminer(&s(None,garde),solde,revoque,doute),Bilan::Quarantaine);
        }
        for preuve in [Preuve::Mac,Preuve::Phy,Preuve::Domaine,Preuve::IrqMasquee,Preuve::Drainage,
                       Preuve::Purge,Preuve::Invalidations] {
            assert_eq!(fin().terminer(&s(Some(preuve),1005),Some(0),true,false),Bilan::Quarantaine);
        }
        assert_eq!(fin().terminer(&s(None,1005),Some(0),true,false),Bilan::RetraitCorrobore);
        println!("Suivi {} | deux passages | perte garde, solde, revocation et veto verifies",if profil==Variante::Alx {"ALX B0"} else {"Intel TGP"});
        for defaut in [1001,1002,1003,1004] {
            assert!(remise(&s(None,defaut),x).is_none());
        }
        let (paire, route) = remise(&s(None, usize::MAX), x).unwrap();
        ethernet_pci::variante::confirmer_repos(p, b, x.phy, false, [&paire[0], &paire[1]])
            .unwrap();
        assert_eq!(route, entree_msi(&s(None, 99), x).unwrap());
        for i in 0..5 {
            let mut autre = x;
            autre.ids[i] += 1;
            assert!(remise(&s(None, usize::MAX), autre).is_none());
        }
        assert!(remise(&s(Some(Preuve::MsiRemappe), usize::MAX), x).is_none());
        assert!(entree_msi(&s(None, 99), x).is_some());
        assert!(entree_msi(&s(Some(Preuve::MsiRemappe), 99), x).is_none());
        for fin in [false, true] {
            let r = repos(&s(None, 99), x, fin).unwrap();
            ethernet_pci::variante::confirmer_repos(p, b, x.phy, fin, [&r[0], &r[1]]).unwrap();
            for preuve in [
                Preuve::Mac,
                Preuve::Phy,
                Preuve::Domaine,
                Preuve::IrqMasquee,
                Preuve::Drainage,
                Preuve::Purge,
                if fin {
                    Preuve::Invalidations
                } else {
                    Preuve::Pages
                },
            ] {
                assert!(repos(&s(Some(preuve), 99), x, fin).is_none());
            }
            for i in 0..2 * n {
                assert!(repos(&s(None, i), x, fin).is_none());
            }
            let mut autre = x;
            autre.ids[4] += 1;
            assert!(repos(&s(None, 99), autre, fin).is_none());
        }
    }
}

mod test_prise;
mod fin_bail;

#[test]
fn scellement_rx_sans_restitution_implicite() {
    for p in PROFILS {
        let mut d = port(p);
        d.preter_rx(bail()).unwrap();
        assert_eq!(d.sceller_rx(bail()),Some([0,1]));
        let mut d = port(p);
        d.preter_rx(bail()).unwrap();
        assert_eq!(d.retirer(bail()),Ok(Etat::Quarantaine));
        assert_eq!(d.sceller_rx(bail()),None);
        let mut autre=bail();
        autre.epoch+=1;
        assert_eq!(port(p).sceller_rx(autre),None);
    }
}

#[allow(dead_code)]
#[path="../../kernel/src/hardware/physical_dma/port_oem.rs"]
mod port_oem;

#[path="../../kernel/src/hardware/physical_dma/suivi_irq.rs"]
mod suivi_irq;

use ethernet_pci::{geometrie,selection};
#[path="../../user/ethernet-pci/offre.rs"]
mod offre;
