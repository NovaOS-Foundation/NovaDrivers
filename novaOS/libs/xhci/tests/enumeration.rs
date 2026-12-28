// SPDX-License-Identifier: MIT
//! Tests hôte du cœur xHCI sur le faux contrôleur.
mod faux;
use faux::*;
use xhci::registres::*;
use xhci::trb::Trb;
use xhci::{Controleur, Erreur};

fn demarre(f: Faux) -> Controleur<Faux> {
    match Controleur::initialiser(f) {
        Ok(c) => c,
        Err(e) => panic!("initialisation : {e:?}"),
    }
}

#[test]
fn initialisation_et_no_op() {
    let mut c = demarre(Faux::neuf(Fautes::default()));
    assert_eq!(c.cap.max_ports, 8);
    assert_eq!(c.cap.nb_protocoles, 2);
    assert_eq!(c.protocole(1), 2);
    assert_eq!(c.protocole(5), 3);
    assert_eq!(c.hw.config & 0xff, 32);
    for _ in 0..300 {
        c.no_op().unwrap(); // > 255 : franchit le Link TRB et bascule le cycle
    }
    assert_eq!(c.anomalies.hors_anneau, 0);
    assert_eq!(c.anomalies.orphelins, 0);
    assert!(c.usbsts() & STS_HCH == 0);
}

#[test]
fn controleur_trouve_en_marche_puis_arrete() {
    let c = demarre(Faux::neuf(Fautes { en_marche: true, ..Default::default() }));
    assert!(c.bilan.trouve_en_marche);
}

#[test]
fn reset_bloque_rend_un_delai() {
    let r = Controleur::initialiser(Faux::neuf(Fautes { reset_bloque: true, ..Default::default() }));
    assert!(matches!(r, Err(Erreur::Delai("reset (HCRST/CNR)"))));
}

#[test]
fn prise_de_possession_bios() {
    let c = demarre(Faux::neuf(Fautes { bios: Some(3), ..Default::default() }));
    assert!(c.bilan.bios_detenteur);
}

#[test]
fn bios_qui_ne_rend_pas_la_main() {
    let r = Controleur::initialiser(Faux::neuf(Fautes { bios: Some(u32::MAX), ..Default::default() }));
    assert!(matches!(r, Err(Erreur::Delai(_))));
}

#[test]
fn scratchpads_publies() {
    let c = demarre(Faux::neuf(Fautes { scratchpad: 5, ..Default::default() }));
    assert_eq!(c.cap.scratchpad, 5);
    assert_eq!(c.hw.scratch_vus, 5);
}

#[test]
fn iova_haute_sans_ac64_refusee() {
    let r = Controleur::initialiser(Faux::neuf(Fautes { sans_ac64: true, iova_haute: true, ..Default::default() }));
    assert!(matches!(r, Err(Erreur::Refus(_))));
}

#[test]
fn tampon_franchissant_64_kio_refuse() {
    let r = Controleur::initialiser(Faux::neuf(Fautes { dma_frontiere: true, ..Default::default() }));
    assert!(matches!(r, Err(Erreur::Refus("tampon DMA non conforme"))));
}

#[test]
fn enumeration_clavier_full_speed() {
    let mut f = Faux::neuf(Fautes::default());
    f.brancher(2, clavier());
    let mut c = demarre(f);
    assert_eq!(c.ports_connectes(), 1 << 2);
    let p = c.enumerer(2).unwrap();
    assert_eq!((p.port, p.vitesse, p.slot), (2, FULL, 1));
    assert_eq!(p.device.vid, 0x0627);
    assert_eq!(p.mps0, 8);
    assert_eq!(p.config.classe_if, 3);
    assert_eq!(p.config.nb_endpoints, 1);
    assert_eq!(p.lus_config, 34);
    assert_eq!(p.etat_slot, 3);
    assert!(c.hw.journal.iter().any(|l| l == "SET_CONFIGURATION 1"));
    assert_eq!(c.anomalies.hors_anneau, 0);
    assert!(c.changements & 1 << 2 != 0);
}

#[test]
fn enumeration_stockage_high_speed_mps_64() {
    let mut f = Faux::neuf(Fautes::default());
    f.brancher(1, stockage());
    let mut c = demarre(f);
    let p = c.enumerer(1).unwrap();
    assert_eq!((p.vitesse, p.mps0), (HIGH, 64));
    assert_eq!((p.config.classe_if, p.config.sous_classe_if, p.config.protocole_if), (8, 6, 0x50));
    assert!(!c.hw.journal.iter().any(|l| l.starts_with("mps0")));
}

#[test]
fn full_speed_mps0_corrige_par_evaluate_context() {
    let mut f = Faux::neuf(Fautes::default());
    let mut k = clavier();
    k.device[7] = 64;
    f.brancher(3, k);
    let mut c = demarre(f);
    let p = c.enumerer(3).unwrap();
    assert_eq!(p.mps0, 64);
    assert!(c.hw.journal.iter().any(|l| l == "mps0 64"));
}

#[test]
fn usb3_sans_reset_de_port() {
    let mut f = Faux::neuf(Fautes::default());
    let mut s = stockage();
    s.vitesse = SUPER;
    s.device[7] = 9;
    s.device[3] = 3;
    f.brancher(6, s);
    let mut c = demarre(f);
    let p = c.enumerer(6).unwrap();
    assert_eq!((p.vitesse, p.mps0, p.device.bcd_usb), (SUPER, 512, 0x0300));
}

#[test]
fn deux_peripheriques_deux_slots() {
    let mut f = Faux::neuf(Fautes::default());
    f.brancher(1, clavier());
    f.brancher(5, { let mut s = stockage(); s.vitesse = SUPER; s.device[7] = 9; s });
    let mut c = demarre(f);
    let a = c.enumerer(1).unwrap();
    let b = c.enumerer(5).unwrap();
    assert_ne!(a.slot, b.slot);
    assert_eq!(c.slot_info(b.slot), Some((5, SUPER)));
}

#[test]
fn stall_reprise_puis_endpoint_reutilisable() {
    for stall_sur_demande in [true, false] {
        stall_repris(stall_sur_demande);
    }
}
fn stall_repris(stall_sur_demande: bool) {
    let mut f = Faux::neuf(Fautes { stall_sur_demande, ..Default::default() });
    let mut k = clavier();
    k.stall = Some((6, 2)); // GET_DESCRIPTOR(Configuration) → Stall
    f.brancher(2, k);
    let mut c = demarre(f);
    assert_eq!(c.enumerer(2).unwrap_err(), Erreur::Stall);
    assert!(c.hw.journal.iter().any(|l| l == "commande 14"), "Reset Endpoint attendu");
    assert!(c.hw.journal.iter().any(|l| l == "commande 16"), "Set TR Dequeue attendu");
    assert!(c.hw.journal.iter().any(|l| l == "commande 10"), "Disable Slot attendu");
    // Le slot libéré est réattribué, le périphérique corrigé s'énumère.
    c.hw.peripheriques[1].as_mut().unwrap().stall = None;
    let p = c.enumerer(2).unwrap();
    assert_eq!(p.slot, 1);
}

#[test]
fn evenements_hors_anneau_ignores_et_comptes() {
    let mut f = Faux::neuf(Fautes { evenement_parasite: true, ..Default::default() });
    f.brancher(2, clavier());
    let mut c = demarre(f);
    c.no_op().unwrap();
    let p = c.enumerer(2).unwrap();
    assert_eq!(p.etat_slot, 3);
    assert!(c.anomalies.hors_anneau >= 2, "parasites comptés : {}", c.anomalies.hors_anneau);
}

#[test]
fn commande_sans_reponse_rend_un_delai() {
    let mut c = demarre(Faux::neuf(Fautes { commandes_muettes: true, ..Default::default() }));
    assert_eq!(c.no_op(), Err(Erreur::Delai("complétion de commande")));
}

#[test]
fn slot_id_hors_plage_refuse() {
    let mut f = Faux::neuf(Fautes { slot_force: Some(40), ..Default::default() });
    f.brancher(2, clavier());
    let mut c = demarre(f);
    assert_eq!(c.enumerer(2).unwrap_err(), Erreur::Refus("Slot ID rendu hors plage"));
}

#[test]
fn port_vide_refuse() {
    let mut c = demarre(Faux::neuf(Fautes::default()));
    assert_eq!(c.enumerer(3).unwrap_err(), Erreur::Refus("port sans périphérique"));
    assert_eq!(c.enumerer(9).unwrap_err(), Erreur::Refus("numéro de port"));
}

#[test]
fn contextes_64_octets() {
    let mut f = Faux::neuf(Fautes { csz64: true, ..Default::default() });
    f.brancher(2, clavier());
    let mut c = demarre(f);
    let p = c.enumerer(2).unwrap();
    assert_eq!(p.etat_slot, 3);
    let e = c.entree(p.slot).unwrap();
    assert_eq!(e.octets, 33 * 64);
}

#[test]
fn trb_setup_et_cycle() {
    let t = Trb::setup(xhci::usb::get_descriptor(1, 0, 18), 3);
    assert_eq!(t.type_(), xhci::trb::SETUP);
    assert_eq!(t.d[2], 8);
    assert_eq!(t.d[0], 0x0100_0680);
    assert_eq!(t.d[1], 0x0012_0000);
    assert!(!t.cycle());
}

#[test]
fn descripteur_configuration_tronque_refuse() {
    let mut c = clavier().config;
    c[18] = 40; // longueur d'un descripteur au-delà de la fin
    assert!(xhci::usb::configuration(&c).is_none());
}
