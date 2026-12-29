// SPDX-License-Identifier: MIT
//! Tests hôte de la pile : hubs, branchement à chaud, admission, appareils
//! malveillants simulés.
mod faux;
use faux::*;
use xhci::pile::{Accord, MAX_PROFONDEUR};
use xhci::politique::{Etape, Fonction};
use xhci::registres::*;
use xhci::{Appareil, Avis, Controleur, Erreur, Pile, Politique};

const STOCKAGE: Politique = Politique { clavier_interne: true, admis: &[(8, 6, 0x50)], supports: false, cles: false };

fn pile(f: Faux, p: Politique) -> Pile<Faux> {
    match Controleur::initialiser(f) {
        Ok(c) => Pile::neuve(c, p),
        Err(e) => panic!("initialisation : {e:?}"),
    }
}
/// Avance jusqu'au repos et rend tous les avis.
fn vivre(p: &mut Pile<Faux>) -> Vec<Avis> {
    let mut v = vec![];
    for _ in 0..12 {
        p.avancer(&mut |a| v.push(a)).expect("contrôleur en panne");
    }
    v
}
fn arrivees(v: &[Avis]) -> Vec<Appareil> {
    v.iter().filter_map(|a| if let Avis::Arrivee(x, ..) = a { Some(*x) } else { None }).collect()
}
fn departs(v: &[Avis]) -> Vec<Appareil> {
    v.iter().filter_map(|a| if let Avis::Depart(x) = a { Some(*x) } else { None }).collect()
}
fn refus(v: &[Avis]) -> Vec<&'static str> {
    v.iter().filter_map(|a| if let Avis::Refus(_, _, m) = a { Some(*m) } else { None }).collect()
}
fn echecs(v: &[Avis]) -> Vec<Erreur> {
    v.iter().filter_map(|a| if let Avis::Echec(_, e) = a { Some(*e) } else { None }).collect()
}
fn demande(v: &[Avis]) -> Option<Appareil> {
    v.iter().find_map(|a| if let Avis::Demande(x, _) = a { Some(*x) } else { None })
}
fn epreuve(v: &[Avis]) -> Option<Appareil> {
    v.iter().find_map(|a| if let Avis::EpreuveRequise(x, _) = a { Some(*x) } else { None })
}
fn neuf() -> Faux {
    Faux::neuf(Fautes::default())
}
/// Appuie puis relâche une touche.
fn taper(p: &mut Pile<Faux>, port: u8, usage: u8) -> Vec<Avis> {
    let mut v = vec![];
    for k in [usage, 0] {
        p.c.hw.donner(port, 0, 0x81, &[0, 0, k, 0, 0, 0, 0, 0]);
        v.extend(vivre(p));
    }
    v
}

// --- Hubs et branchement à chaud ----------------------------------------------

#[test]
fn hub_puis_appareil_derriere() {
    let mut f = neuf();
    f.brancher(1, hub(4, HIGH));
    let mut p = pile(f, STOCKAGE);
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
    assert!(p.c.hw.journal.iter().any(|l| l == "hub slot 1 ports 4"));
    p.c.hw.sur_hub(1, 0, 3, Some(stockage()));
    let v = vivre(&mut p);
    let a = arrivees(&v)[0];
    let place = p.c.place(a.slot()).unwrap();
    assert_eq!((place.port, place.route, place.profondeur, place.parent, place.port_parent, place.tt), (1, 3, 1, 1, 3, (0, 0)));
    assert_eq!(p.c.anomalies.hors_anneau, 0);
    assert_eq!(p.c.anomalies.orphelins, 0);
}

#[test]
fn hub_d_appareils_muets_ne_fige_pas_l_usb() {
    let mut f = neuf();
    f.brancher(1, hub(15, HIGH));
    f.brancher(2, clavier());
    let mut p = pile(f, STOCKAGE);
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
    let debut = p.c.hw.temps_us;
    let mut v = vec![];
    for i in 1..=15 {
        p.c.hw.sur_hub(1, 0, i, Some(FauxPeripherique { muet: true, ..clavier() }));
        v.extend(vivre(&mut p));
    }
    assert_eq!(echecs(&v), [Erreur::Delai("transfert de contrôle"); 15]);
    // Un seul a droit au délai entier : cinq secondes, et non soixante-quinze.
    assert!(p.c.hw.temps_us - debut < 16_000_000, "{} us", p.c.hw.temps_us - debut);
    // Le délai court vaut pour cette branche ; un appareil honnête y répond bien avant.
    p.c.hw.sur_hub(1, 0, 3, Some(stockage()));
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
}

#[test]
fn appareils_deja_derriere_un_hub_au_demarrage() {
    let mut f = neuf();
    let mut h = hub(2, HIGH);
    let x = &mut h.hub.as_mut().unwrap().ports[1];
    (x.etat, x.app) = (0x501, Some(Box::new(stockage()))); // sans changement signalé
    f.brancher(1, h);
    let mut p = pile(f, STOCKAGE);
    assert_eq!(arrivees(&vivre(&mut p)).len(), 2);
}

#[test]
fn traducteur_herite_dans_la_branche() {
    let mut f = neuf();
    f.brancher(2, hub(4, HIGH));
    let mut p = pile(f, Politique { clavier_interne: true, admis: &[], supports: false, cles: false });
    vivre(&mut p);
    p.c.hw.sur_hub(2, 0, 4, Some(hub(4, FULL)));
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
    p.c.hw.sur_hub(2, 4, 2, Some(clavier()));
    let k = demande(&vivre(&mut p)).unwrap();
    let q = p.c.place(k.slot()).unwrap();
    assert_eq!((q.route, q.profondeur, q.tt), (0x24, 2, (1, 4)));
}

#[test]
fn hub_superspeed() {
    let mut f = neuf();
    f.brancher(5, hub(4, SUPER));
    let mut p = pile(f, STOCKAGE);
    vivre(&mut p);
    assert!(p.c.hw.journal.iter().any(|l| l == "SET_HUB_DEPTH 0"));
    let mut s = stockage();
    (s.vitesse, s.device[7]) = (SUPER, 9);
    p.c.hw.sur_hub(5, 0, 1, Some(s));
    let v = vivre(&mut p);
    assert_eq!(p.c.place(arrivees(&v)[0].slot()).unwrap().vitesse, SUPER);
}

#[test]
fn retrait_d_un_hub_emporte_sa_descendance() {
    let mut f = neuf();
    f.brancher(1, hub(4, HIGH));
    let mut p = pile(f, STOCKAGE);
    let h = arrivees(&vivre(&mut p))[0];
    p.c.hw.sur_hub(1, 0, 1, Some(hub(4, HIGH)));
    let h2 = arrivees(&vivre(&mut p))[0];
    p.c.hw.sur_hub(1, 1, 2, Some(stockage()));
    let s = arrivees(&vivre(&mut p))[0];
    p.recevoir(s, 3, 512).unwrap();
    p.c.hw.debrancher(1);
    assert_eq!(departs(&vivre(&mut p)), [s, h2, h], "les plus profonds d'abord");
    assert_eq!(p.recolter(s, 3, &mut []), Some(Err(Erreur::Deconnecte)));
    assert!((1..=32).all(|s| p.c.place(s).is_none()));
}

#[test]
fn cascade_limitee() {
    let mut f = neuf();
    f.brancher(1, hub(1, HIGH));
    let mut p = pile(f, STOCKAGE);
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
    let mut route = 0;
    for n in 1..=MAX_PROFONDEUR as u32 {
        p.c.hw.sur_hub(1, route, 1, Some(hub(1, HIGH)));
        let v = vivre(&mut p);
        if n < MAX_PROFONDEUR as u32 {
            assert_eq!(arrivees(&v).len(), 1, "hub {n}");
        } else {
            assert_eq!(echecs(&v), [Erreur::Refus("trop de hubs en cascade")]);
        }
        route = route << 4 | 1;
    }
}

#[test]
fn retrait_en_vol_et_nouvelle_incarnation() {
    let mut f = neuf();
    f.brancher(1, stockage());
    let mut p = pile(f, STOCKAGE);
    let a = arrivees(&vivre(&mut p))[0];
    p.recevoir(a, 3, 512).unwrap();
    p.emettre(a, 4, &[7; 31]).unwrap();
    assert_eq!(p.c.hw.app(1, 0).unwrap().recus, [7; 31]);
    p.c.hw.debrancher(1);
    assert_eq!(departs(&vivre(&mut p)), [a]);
    // Le successeur occupe le même slot ; l'ancienne désignation reste morte.
    p.c.hw.brancher(1, stockage());
    let b = arrivees(&vivre(&mut p))[0];
    assert_eq!(a.slot(), b.slot());
    assert_ne!(a, b);
    assert_eq!(p.recevoir(a, 3, 512), Err(Erreur::Deconnecte));
    p.recevoir(b, 3, 512).unwrap();
    p.c.hw.donner(1, 0, 0x81, &[9; 512]);
    vivre(&mut p);
    let mut l = [0; 512];
    assert_eq!(p.recolter(b, 3, &mut l), Some(Ok(512)));
    assert_eq!(l, [9; 512]);
}

#[test]
fn rebranchement_rapide_vu_comme_un_nouvel_appareil() {
    let mut f = neuf();
    f.brancher(1, stockage());
    let mut p = pile(f, STOCKAGE);
    let a = arrivees(&vivre(&mut p))[0];
    p.c.hw.brancher(1, stockage()); // jamais vu débranché : seul CSC le dit
    let v = vivre(&mut p);
    assert_eq!(departs(&v), [a]);
    assert_eq!(arrivees(&v).len(), 1);
}

#[test]
fn memoire_reutilisee_apres_beaucoup_de_branchements() {
    let mut f = neuf();
    f.brancher(1, hub(4, HIGH));
    let mut p = pile(f, STOCKAGE);
    vivre(&mut p);
    // Bien plus que ce que l'arène contiendrait sans réutilisation.
    for i in 0..400 {
        p.c.hw.sur_hub(1, 0, 2, Some(stockage()));
        assert_eq!(arrivees(&vivre(&mut p)).len(), 1, "tour {i}");
        p.c.hw.sur_hub(1, 0, 2, None);
        assert_eq!(departs(&vivre(&mut p)).len(), 1, "tour {i}");
    }
    assert_eq!(p.c.slots_perdus, 0);
}

#[test]
fn memoire_condamnee_si_disable_slot_echoue() {
    let mut f = neuf();
    f.brancher(1, stockage());
    let mut p = pile(f, STOCKAGE);
    vivre(&mut p);
    let avant = p.c.entree(1).unwrap().iova;
    p.c.hw.fautes.disable_refuse = true;
    p.c.hw.debrancher(1);
    vivre(&mut p);
    assert_eq!(p.c.slots_perdus, 1);
    p.c.hw.fautes.disable_refuse = false;
    p.c.hw.brancher(1, stockage());
    let b = arrivees(&vivre(&mut p))[0];
    assert_ne!(p.c.entree(b.slot()).unwrap().iova, avant);
}

#[test]
fn stall_puis_relance() {
    let mut f = neuf();
    f.brancher(1, stockage());
    let mut p = pile(f, STOCKAGE);
    let a = arrivees(&vivre(&mut p))[0];
    p.recevoir(a, 3, 64).unwrap();
    p.c.hw.donner(1, 0, 0x81, &[]);
    vivre(&mut p);
    assert_eq!(p.recolter(a, 3, &mut [0; 64]), Some(Err(Erreur::Stall)));
    p.relancer(a, 3, true).unwrap();
    assert!(p.c.hw.journal.iter().any(|l| l == "CLEAR_HALT 0x81"));
    p.recevoir(a, 3, 64).unwrap();
    p.c.hw.donner(1, 0, 0x81, &[5; 13]);
    vivre(&mut p);
    assert_eq!(p.recolter(a, 3, &mut [0; 64]), Some(Ok(13)));
}

#[test]
fn transfert_annule() {
    let mut f = neuf();
    f.brancher(1, stockage());
    let mut p = pile(f, STOCKAGE);
    let a = arrivees(&vivre(&mut p))[0];
    p.recevoir(a, 3, 64).unwrap();
    assert_eq!(p.recevoir(a, 3, 64), Err(Erreur::Refus("endpoint occupé")));
    p.relancer(a, 3, false).unwrap();
    p.recevoir(a, 3, 64).unwrap();
    p.c.hw.donner(1, 0, 0x81, &[1; 64]);
    vivre(&mut p);
    assert_eq!(p.recolter(a, 3, &mut [0; 64]), Some(Ok(64)));
    assert_eq!(p.c.anomalies.orphelins, 0);
}

#[test]
fn beaucoup_de_transferts_franchissent_le_lien() {
    let mut f = neuf();
    f.brancher(1, stockage());
    let mut p = pile(f, STOCKAGE);
    let a = arrivees(&vivre(&mut p))[0];
    for i in 0..700u32 {
        p.recevoir(a, 3, 16).unwrap();
        p.c.hw.donner(1, 0, 0x81, &[i as u8; 16]);
        p.avancer(&mut |_| {}).unwrap();
        let mut b = [0; 16];
        assert_eq!(p.recolter(a, 3, &mut b), Some(Ok(16)));
        assert_eq!(b, [i as u8; 16]);
    }
}

// --- Admission --------------------------------------------------------------------

#[test]
fn appareil_inconnu_refuse_sans_etre_configure() {
    let mut f = neuf();
    f.brancher(1, stockage());
    let mut p = pile(f, Politique::ordinaire(true));
    let v = vivre(&mut p);
    assert_eq!(refus(&v), ["appareil non pris en charge"], "un seul avis, pas de nouvel essai");
    assert!(!p.c.hw.journal.iter().any(|l| l.starts_with("SET_CONFIGURATION")));
    assert!(p.c.place(1).is_none());
}

#[test]
fn nouveau_clavier_bloque_jusqu_a_l_accord() {
    let mut f = neuf();
    f.brancher(2, clavier());
    let mut p = pile(f, Politique::ordinaire(true));
    let v = vivre(&mut p);
    let k = demande(&v).unwrap();
    assert!(arrivees(&v).is_empty());
    assert!(!p.c.hw.journal.iter().any(|l| l.starts_with("SET_CONFIGURATION")), "muet tant qu'il attend");
    // Un clavier ne s'accepte pas lui-même.
    assert_eq!(p.accepter(k, Accord::Clavier(k), &mut |_| {}), Err(Erreur::Refus("accord sans clavier autorisé")));
    let mut v = vec![];
    p.accepter(k, Accord::ClavierInterne, &mut |a| v.push(a)).unwrap();
    assert_eq!(arrivees(&v), [k]);
    let v = taper(&mut p, 2, 4);
    assert!(v.contains(&Avis::Rapport(k, [0, 0, 4, 0, 0, 0, 0, 0])));
    // Rebranché, il redevient inconnu.
    p.c.hw.debrancher(2);
    vivre(&mut p);
    p.c.hw.brancher(2, clavier());
    assert!(demande(&vivre(&mut p)).is_some());
}

#[test]
fn accord_interne_refuse_sans_clavier_interne() {
    let mut f = neuf();
    f.brancher(2, clavier());
    let mut p = pile(f, Politique::ordinaire(false));
    let k = epreuve(&vivre(&mut p)).unwrap();
    assert!(p.accepter(k, Accord::ClavierInterne, &mut |_| {}).is_err());
}

#[test]
fn premier_clavier_recopie_le_code() {
    let mut f = neuf();
    f.brancher(2, clavier());
    f.brancher(3, clavier());
    let mut p = pile(f, Politique::ordinaire(false));
    let v = vivre(&mut p);
    let k = epreuve(&v).unwrap();
    let second = demande(&v).unwrap();
    p.eprouver(k, [1, 0, 9, 9, 5, 2], &mut |_| {}).unwrap();
    let mut v = vec![];
    // 1, une lettre ignorée, 0, 9 deux fois au pavé, 5, 2.
    for t in [0x1e, 0x04, 0x27, 0x61, 0x61, 0x22, 0x1f] {
        v.extend(taper(&mut p, 2, t));
    }
    assert_eq!(v[0], Avis::Epreuve(k, Etape::Reussie), "rien ne sort avant la réussite");
    assert_eq!(arrivees(&v), [k]);
    // Le premier peut maintenant accepter le second.
    p.accepter(second, Accord::Clavier(k), &mut |_| {}).unwrap();
}

#[test]
fn trois_codes_faux_ecartent_le_clavier_puis_le_suivant_est_eprouve() {
    let mut f = neuf();
    f.brancher(2, clavier());
    f.brancher(3, clavier());
    let mut p = pile(f, Politique::ordinaire(false));
    let v = vivre(&mut p);
    let (k, second) = (epreuve(&v).unwrap(), demande(&v).unwrap());
    p.eprouver(k, [1; 6], &mut |_| {}).unwrap();
    let mut v = vec![];
    for _ in 0..18 {
        v.extend(taper_si_present(&mut p, k, 2, 0x1f));
    }
    let e: Vec<_> = v.iter().filter_map(|a| if let Avis::Epreuve(_, e) = a { Some(*e) } else { None }).collect();
    assert_eq!(e, [Etape::Recommencer, Etape::Recommencer, Etape::Echouee]);
    assert!(!p.present(k));
    assert_eq!(epreuve(&v), Some(second));
}
fn taper_si_present(p: &mut Pile<Faux>, k: Appareil, port: u8, t: u8) -> Vec<Avis> {
    if p.present(k) { taper(p, port, t) } else { vec![] }
}

#[test]
fn session_verrouillee_rien_de_nouveau() {
    let mut f = neuf();
    f.brancher(1, hub(4, HIGH));
    f.brancher(2, clavier());
    let mut p = pile(f, Politique::ordinaire(true));
    let v = vivre(&mut p);
    let k = demande(&v).unwrap();
    p.accepter(k, Accord::ClavierInterne, &mut |_| {}).unwrap();
    p.verrouiller(&mut |_| {}).unwrap();
    let slots = p.c.hw.journal.iter().filter(|l| *l == "commande 9").count();
    p.c.hw.sur_hub(1, 0, 1, Some(clavier()));
    p.c.hw.brancher(3, clavier());
    let v = vivre(&mut p);
    assert!(v.is_empty(), "{v:?}");
    assert_eq!(p.c.hw.journal.iter().filter(|l| *l == "commande 9").count(), slots, "même pas adressé");
    // Le clavier déjà autorisé sert encore à déverrouiller.
    assert!(!taper(&mut p, 2, 4).is_empty());
    p.deverrouiller();
    let v = vivre(&mut p);
    assert_eq!(v.iter().filter(|a| matches!(a, Avis::Demande(..))).count(), 2);
    assert!(arrivees(&v).is_empty());
}

#[test]
fn verrouillage_annule_les_demandes() {
    let mut f = neuf();
    f.brancher(2, clavier());
    let mut p = pile(f, Politique::ordinaire(true));
    let k = demande(&vivre(&mut p)).unwrap();
    p.verrouiller(&mut |_| {}).unwrap();
    assert!(p.accepter(k, Accord::ClavierInterne, &mut |_| {}).is_err());
    assert!(!p.present(k));
}

// --- Appareils malveillants --------------------------------------------------------

/// Ajoute une interface à une configuration et corrige l'en-tête.
fn ajouter(a: &mut FauxPeripherique, d: &[u8]) {
    a.config.extend_from_slice(d);
    a.config[4] += 1;
    let l = a.config.len() as u16;
    a.config[2..4].copy_from_slice(&l.to_le_bytes());
}

#[test]
fn cle_qui_contient_un_clavier_jugee_comme_un_clavier() {
    let mut f = neuf();
    let mut s = stockage();
    ajouter(&mut s, &[9, 4, 1, 0, 1, 3, 1, 1, 0, 7, 5, 0x83, 3, 8, 0, 10]);
    f.brancher(1, s);
    let mut p = pile(f, STOCKAGE);
    let v = vivre(&mut p);
    assert!(arrivees(&v).is_empty());
    let k = demande(&v).unwrap();
    let mut v = vec![];
    p.accepter(k, Accord::ClavierInterne, &mut |a| v.push(a)).unwrap();
    assert!(matches!(v[0], Avis::Arrivee(_, _, Fonction::Clavier(i)) if i.numero == 1));
    // La partie stockage n'est jamais confiée.
    assert_eq!(p.recevoir(k, 3, 512), Err(Erreur::Refus("appareil ou endpoint non confié")));
}

#[test]
fn hub_composite_et_double_clavier_refuses() {
    let mut f = neuf();
    let mut h = hub(4, HIGH);
    ajouter(&mut h, &[9, 4, 1, 0, 1, 3, 1, 1, 0, 7, 5, 0x83, 3, 8, 0, 4]);
    f.brancher(1, h);
    let mut k = clavier();
    ajouter(&mut k, &[9, 4, 1, 0, 1, 3, 1, 1, 0, 7, 5, 0x83, 3, 8, 0, 10]);
    f.brancher(2, k);
    let mut p = pile(f, STOCKAGE);
    assert_eq!(refus(&vivre(&mut p)), ["hub composite", "plusieurs claviers dans un appareil"]);
}

#[test]
fn descripteurs_pieges_refuses() {
    let pieges: [(&str, fn(&mut FauxPeripherique)); 13] = [
        ("longueur totale énorme", |a| a.config[2..4].copy_from_slice(&[0xff, 0xff])),
        ("longueur totale trop longue", |a| a.config[2] += 8),
        ("longueur totale nulle", |a| a.config[2] = 0),
        ("longueur de descripteur nulle", |a| a.config[9] = 0),
        ("descripteur au-delà de la fin", |a| a.config[25] = 200),
        ("trop d'interfaces annoncées", |a| a.config[4] = 9),
        ("aucune interface", |a| a.config[4] = 0),
        ("endpoint 0", |a| a.config[20] = 0x80),
        ("endpoint en double", |a| a.config[27] = 0x81),
        ("paquet nul", |a| a.config[22..24].copy_from_slice(&[0, 0])),
        ("paquet trop grand", |a| a.config[22..24].copy_from_slice(&[0xff, 0x07])),
        ("configuration 0", |a| a.config[5] = 0),
        ("mps0 aberrant", |a| a.device[7] = 255),
    ];
    for (nom, piege) in pieges {
        let mut f = neuf();
        let mut s = stockage();
        piege(&mut s);
        f.brancher(1, s);
        f.brancher(2, stockage());
        let mut p = pile(f, STOCKAGE);
        let v = vivre(&mut p);
        assert_eq!(echecs(&v).len(), 1, "{nom} : {v:?}");
        assert_eq!(arrivees(&v).len(), 1, "{nom} : le voisin n'en souffre pas");
        assert_eq!(p.c.slots_perdus, 0, "{nom}");
    }
}

#[test]
fn configuration_qui_change_entre_deux_lectures() {
    // Anodine à la première lecture, clavier en plus à la seconde.
    let mut f = neuf();
    let mut s = stockage();
    let mut t = s.clone();
    ajouter(&mut t, &[9, 4, 1, 0, 1, 3, 1, 1, 0, 7, 5, 0x83, 3, 8, 0, 10]);
    s.config_seconde = Some(t.config);
    f.brancher(1, s);
    let mut p = pile(f, STOCKAGE);
    let v = vivre(&mut p);
    assert!(arrivees(&v).is_empty() && echecs(&v).len() == 1, "{v:?}");
}

#[test]
fn hub_aux_ports_impossibles() {
    for n in [0u8, 16, 200] {
        let mut f = neuf();
        f.brancher(1, hub(n, HIGH));
        let mut p = pile(f, STOCKAGE);
        assert_eq!(echecs(&vivre(&mut p)), [Erreur::Refus("descripteur Hub")], "{n} ports");
    }
}

#[test]
fn residu_mensonger_n_expose_rien() {
    let mut f = neuf();
    f.brancher(1, stockage());
    let mut p = pile(f, STOCKAGE);
    let a = arrivees(&vivre(&mut p))[0];
    p.c.hw.app(1, 0).unwrap().residu_faux = 1000;
    p.recevoir(a, 3, 64).unwrap();
    p.c.hw.donner(1, 0, 0x81, &[1; 13]);
    vivre(&mut p);
    let mut l = [0; 64];
    assert_eq!(p.recolter(a, 3, &mut l), Some(Err(Erreur::Completion(5))));
    assert_eq!(l, [0; 64]);
}

#[test]
fn budget_de_courant() {
    let mut f = neuf();
    let mut h = hub(4, HIGH);
    h.hub.as_mut().unwrap().autonome = false;
    h.config[8] = 50; // 100 mA
    f.brancher(1, h);
    let mut p = pile(f, STOCKAGE);
    vivre(&mut p);
    let mut s = stockage();
    s.config[8] = 51; // 102 mA derrière un hub sans alimentation propre
    p.c.hw.sur_hub(1, 0, 1, Some(s));
    assert_eq!(refus(&vivre(&mut p)), ["budget de courant dépassé"]);
    p.c.hw.sur_hub(1, 0, 2, Some(stockage())); // 100 mA
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
}

#[test]
fn budget_d_adresses() {
    let mut f = neuf();
    f.brancher(1, hub(15, HIGH));
    f.brancher(2, hub(15, HIGH));
    f.brancher(3, hub(15, HIGH));
    let mut p = pile(f, STOCKAGE);
    assert_eq!(arrivees(&vivre(&mut p)).len(), 3);
    let mut admis = 3;
    for r in 1..=3 {
        for n in 1..=15 {
            p.c.hw.sur_hub(r, 0, n, Some(stockage()));
            let v = vivre(&mut p);
            if admis < 32 {
                assert_eq!(arrivees(&v).len(), 1);
                admis += 1;
            } else {
                assert_eq!(echecs(&v), [Erreur::Refus("budget d'adresses épuisé")]);
            }
        }
    }
}

#[test]
fn clavier_aux_rapports_tronques_ecarte() {
    let mut f = neuf();
    f.brancher(2, clavier());
    let mut p = pile(f, Politique::ordinaire(true));
    let k = demande(&vivre(&mut p)).unwrap();
    p.accepter(k, Accord::ClavierInterne, &mut |_| {}).unwrap();
    let mut v = vec![];
    for _ in 0..3 {
        p.c.hw.donner(2, 0, 0x81, &[0, 0, 4]);
        v.extend(vivre(&mut p));
    }
    assert!(!v.iter().any(|a| matches!(a, Avis::Rapport(..))));
    assert_eq!(departs(&v), [k]);
    assert!(vivre(&mut p).is_empty(), "écarté jusqu'au prochain branchement");
}

#[test]
fn descripteurs_aleatoires_sans_panique() {
    // Suite pseudo-aléatoire fixe : chaque octet d'une configuration valide
    // est remplacé, puis des blocs entiers sont tirés au hasard.
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    let mut alea = || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x as u8
    };
    for base in [clavier().config, stockage().config, hub(4, HIGH).config] {
        for i in 0..base.len() {
            for v in 0..=255 {
                let mut c = base.clone();
                c[i] = v;
                verifier(&c);
            }
        }
    }
    for l in 0..400usize {
        for _ in 0..200 {
            let mut c: Vec<u8> = (0..l).map(|_| alea()).collect();
            if l >= 9 {
                (c[0], c[1]) = (9, 2);
                c[2..4].copy_from_slice(&(l as u16).to_le_bytes());
            }
            verifier(&c);
            let _ = xhci::usb::descripteur_hub(&c, l % 2 == 0);
        }
    }
}
fn verifier(c: &[u8]) {
    for v in [LOW, FULL, HIGH, SUPER] {
        if let Some(r) = xhci::usb::interfaces(c, v) {
            let mut vus = 0u32;
            for e in r.liste().iter().flat_map(|i| i.endpoints()) {
                assert!((2..32).contains(&e.dci()) && e.mps > 0 && vus & 1 << e.dci() == 0);
                vus |= 1 << e.dci();
            }
        }
    }
}

#[test]
fn clavier_juge_par_l_appelant() {
    let mut f = neuf();
    f.brancher(2, clavier());
    let mut p = pile(f, Politique::ordinaire(true));
    let k = demande(&vivre(&mut p)).unwrap();
    assert_eq!(p.appareil(k.slot(), k.date() + 1), None, "une décision périmée ne désigne personne");
    let k = p.appareil(k.slot(), k.date()).unwrap();
    p.faire_juger(k, &mut |_| {}).unwrap();
    let v = taper(&mut p, 2, 0x1e);
    assert!(v.iter().any(|a| matches!(a, Avis::AJuger(x, _) if *x == k)));
    assert!(!v.iter().any(|a| matches!(a, Avis::Rapport(..) | Avis::Arrivee(..))));
    p.admettre(k, &mut |_| {}).unwrap();
    assert!(taper(&mut p, 2, 0x1f).iter().any(|a| matches!(a, Avis::Rapport(..))));
}

#[test]
fn verrouillage_retire_un_clavier_juge() {
    let mut f = neuf();
    f.brancher(2, clavier());
    let mut p = pile(f, Politique::ordinaire(true));
    let k = demande(&vivre(&mut p)).unwrap();
    p.faire_juger(k, &mut |_| {}).unwrap();
    p.verrouiller(&mut |_| {}).unwrap();
    assert!(!p.present(k) && p.admettre(k, &mut |_| {}).is_err());
}

#[test]
fn sans_accord_exterieur_l_appelant_ne_juge_rien() {
    let mut f = neuf();
    f.brancher(2, clavier());
    let mut p = pile(f, Politique::ordinaire(false));
    let k = epreuve(&vivre(&mut p)).unwrap();
    assert!(p.faire_juger(k, &mut |_| {}).is_err() && p.admettre(k, &mut |_| {}).is_err());
}

// --- Clé de sécurité ----------------------------------------------------------

const CLES: Politique = Politique { cles: true, ..Politique::ordinaire(true) };
const ENTREE: u8 = 9; // 0x84
const SORTIE: u8 = 8; // 0x04

#[test]
fn cle_de_securite_ouverte_sans_son_clavier() {
    let mut f = neuf();
    f.brancher(1, yubikey());
    let mut p = pile(f, CLES);
    let v = vivre(&mut p);
    let a = arrivees(&v)[0];
    assert!(v.iter().any(|a| matches!(a, Avis::Arrivee(_, d, Fonction::Cle(i)) if i.numero == 1 && d.interfaces.carte().is_some())));
    assert!(demande(&v).is_none() && epreuve(&v).is_none());
    // Une clé piégée tape sur son clavier : personne ne l'écoute.
    assert!(taper(&mut p, 1, 0x04).is_empty());
    for dci in [3, 7] {
        assert!(p.recevoir(a, dci, 8).is_err(), "endpoint {dci}");
    }
    p.recevoir(a, ENTREE, 64).unwrap();
    // Sa carte à puce, au repos.
    assert!(p.oublier(a, 4).is_ok() && p.oublier(a, 5).is_ok() && p.oublier(a, ENTREE).is_err());
    p.emettre(a, SORTIE, &[7; 64]).unwrap();
    p.c.hw.donner(1, 0, 0x84, &[9; 64]);
    vivre(&mut p);
    let mut b = [0; 64];
    assert_eq!((p.recolter(a, ENTREE, &mut b), b), (Some(Ok(64)), [9; 64]));
    assert_eq!(p.c.hw.app(1, 0).unwrap().recus, [7; 64]);
    p.c.hw.debrancher(1);
    assert_eq!(departs(&vivre(&mut p)), [a]);
}

#[test]
fn cle_de_securite_douteuse_jugee_comme_un_clavier() {
    let rapports: [&[u8]; 6] = [
        &[],
        // Souris, puis une seconde collection cachée après celle de la clé.
        &[0x05, 1, 0x09, 2, 0xa1, 1, 0xc0],
        &[0x06, 0xd0, 0xf1, 0x09, 1, 0xa1, 1, 0xc0, 0x05, 1, 0x09, 6, 0xa1, 1, 0xc0],
        &[0x06, 0xd0, 0xf1, 0x09, 1, 0xa1, 1],
        &[0x06, 0xd0, 0xf1, 0x09, 1, 0xa1, 1, 0xc0, 0xc0],
        &[0xfe, 0xd0, 0xf1, 0x09, 1, 0xa1, 1, 0xc0],
    ];
    for r in rapports {
        let mut y = yubikey();
        y.config[9 + 25 + 9 + 7] = r.len() as u8;
        y.rapport = r.to_vec();
        let mut f = neuf();
        f.brancher(1, y);
        let v = vivre(&mut pile(f, CLES));
        assert!(arrivees(&v).is_empty() && demande(&v).is_some(), "{r:02x?}");
    }
    // Rapport plus court qu'annoncé, ou refusé.
    for faute in 0..2 {
        let mut y = yubikey();
        if faute == 0 { y.rapport.pop(); } else { y.stall = Some((6, 0x22)); }
        let mut f = neuf();
        f.brancher(1, y);
        let v = vivre(&mut pile(f, CLES));
        assert!(arrivees(&v).is_empty() && demande(&v).is_some());
    }
}

#[test]
fn une_seule_cle_de_securite_a_la_fois() {
    let mut f = neuf();
    f.brancher(1, yubikey());
    f.brancher(2, yubikey());
    let mut p = pile(f, CLES);
    let v = vivre(&mut p);
    assert_eq!((arrivees(&v).len(), refus(&v)), (1, vec!["une seule clé de sécurité à la fois"]));
    // La seconde, restée branchée, remplace la première dès qu'elle part.
    p.c.hw.debrancher(1);
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
    // Sauf session verrouillée : seulement quand une clé est attendue.
    p.c.hw.brancher(1, yubikey());
    vivre(&mut p);
    p.verrouiller(&mut |_| ()).unwrap();
    p.c.hw.debrancher(2);
    assert!(arrivees(&vivre(&mut p)).is_empty());
    p.chercher_cle(true);
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
}

/// Un branchement manqué sur un vrai PC : l'attente d'une clé donne une autre chance.
#[test]
fn cle_attendue_revue_sans_la_rebrancher() {
    let mut f = neuf();
    let mut y = yubikey();
    y.stall = Some((6, 2));
    f.brancher(1, y);
    let mut p = pile(f, CLES);
    assert!(arrivees(&vivre(&mut p)).is_empty());
    p.c.hw.app(1, 0).unwrap().stall = None;
    assert!(arrivees(&vivre(&mut p)).is_empty(), "le port reste écarté");
    p.chercher_cle(true);
    assert_eq!(arrivees(&vivre(&mut p)).len(), 1);
}

/// Interface illisible au démarrage : prise pour un clavier, la clé occupe son port.
#[test]
fn cle_prise_pour_un_clavier_relue_quand_elle_est_attendue() {
    let mut f = neuf();
    let mut y = yubikey();
    y.stall = Some((6, 0x22));
    f.brancher(1, y);
    f.brancher(2, clavier());
    let mut p = pile(f, CLES);
    let v = vivre(&mut p);
    assert!(arrivees(&v).is_empty() && v.iter().filter(|a| matches!(a, Avis::Demande(..))).count() == 2);
    p.c.hw.app(1, 0).unwrap().stall = None;
    assert!(vivre(&mut p).is_empty());
    p.chercher_cle(true);
    let v = vivre(&mut p);
    assert_eq!((arrivees(&v).len(), departs(&v).len()), (1, 1), "le vrai clavier attend toujours");
    assert!(demande(&v).is_none());
}

#[test]
fn cle_reprise_sans_la_rebrancher() {
    let mut f = neuf();
    f.brancher(1, yubikey());
    let mut p = pile(f, CLES);
    let a = arrivees(&vivre(&mut p))[0];
    p.recevoir(a, ENTREE, 64).unwrap();
    assert!(p.recevoir(a, ENTREE, 64).is_err(), "endpoint occupé");
    p.reprendre_cle(a);
    let v = vivre(&mut p);
    assert_eq!(departs(&v), [a]);
    let b = arrivees(&v)[0];
    p.recevoir(b, ENTREE, 64).unwrap();
    // Une reprise périmée ne touche pas la clé présente.
    p.reprendre_cle(a);
    assert!(vivre(&mut p).is_empty() && p.present(b));
}

#[test]
fn session_verrouillee_n_accepte_qu_une_cle_attendue() {
    let mut p = pile(neuf(), CLES);
    vivre(&mut p);
    p.verrouiller(&mut |_| ()).unwrap();
    p.c.hw.brancher(1, yubikey());
    p.c.hw.brancher(2, clavier());
    assert!(vivre(&mut p).is_empty(), "rien n'est examiné");
    p.chercher_cle(true);
    let v = vivre(&mut p);
    assert_eq!(arrivees(&v).len(), 1);
    assert!(demande(&v).is_none(), "le clavier reste dehors");
    p.chercher_cle(false);
    p.c.hw.debrancher(1);
    vivre(&mut p);
    p.c.hw.brancher(1, yubikey());
    assert!(arrivees(&vivre(&mut p)).is_empty());
    // Déverrouillée : le clavier est enfin demandé.
    p.deverrouiller();
    let v = vivre(&mut p);
    assert!(arrivees(&v).len() == 1 && demande(&v).is_some());
}
