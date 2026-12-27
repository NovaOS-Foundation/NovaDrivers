// SPDX-License-Identifier: MIT
//! Tests hôte de l'échange CCID, carte honnête puis cartes hostiles.
use xhci::{carte::*, cle::{Motif, Suite}};

fn reponse(genre: u8, rang: u8, etat: u8, corps: &[u8]) -> Vec<u8> {
    let mut m = vec![genre, corps.len() as u8, (corps.len() >> 8) as u8, 0, 0, 0, rang, etat, 0, 0];
    m.extend(corps);
    m
}
fn commencer(e: &mut Echange, c: &[u8]) -> bool {
    e.commencer(c.len(), |b| { b.copy_from_slice(c); true })
}
fn emis(e: &mut Echange) -> Vec<u8> {
    let mut m = [0xa5; MESSAGE_MAX];
    let n = e.a_emettre(&mut m);
    m[..n].to_vec()
}
fn donner(e: &mut Echange, m: &[u8]) -> Suite {
    let mut s = Suite::EnCours;
    for p in m.chunks(64) {
        s = e.recevoir(p, p.len() < 64);
    }
    s
}

#[test]
fn toutes_les_longueurs() {
    let mut e = Echange::neuf();
    for n in [4, 53, 54, 55, COMMANDE_MAX] {
        let c: Vec<u8> = (0..n).map(|i| i as u8).collect();
        assert!(commencer(&mut e, &c));
        let m = emis(&mut e);
        assert_eq!((m[0], m[1] as usize | (m[2] as usize) << 8, &m[10..]), (0x6f, n, &c[..]));
        assert!(emis(&mut e).is_empty(), "un seul message à la fois");
        let r: Vec<u8> = (0..n.clamp(2, REPONSE_MAX)).map(|i| !i as u8).collect();
        assert_eq!(donner(&mut e, &reponse(0x80, m[6], 0x80, &[])), Suite::EnCours, "temps demandé");
        assert_eq!(donner(&mut e, &reponse(0x80, m[6].wrapping_sub(1), 0, &[0x90, 0])), Suite::EnCours, "réponse d'avant");
        assert_eq!(donner(&mut e, &reponse(0x80, m[6], 0, &r)), Suite::Finie(r.len()));
        assert_eq!(e.reponse(), r);
        // Paquet vide qui termine un message de 64 octets.
        assert_eq!(e.recevoir(&[], true), Suite::EnCours);
        e.oublier();
        assert!(e.reponse().is_empty() && !e.en_cours());
    }
    assert!(!commencer(&mut e, &[0, 1, 2]) && !commencer(&mut e, &[0; COMMANDE_MAX + 1]) && !e.en_cours());
}

#[test]
fn select_remet_la_carte_a_zero() {
    let mut e = Echange::neuf();
    assert!(commencer(&mut e, &[0, 0xa4, 4, 0, 1, 9]));
    for (genre, rendu, etat) in [(0x63, 0x81, 0x41), (0x62, 0x80, 0)] {
        let m = emis(&mut e);
        assert_eq!((m[0], m.len()), (genre, 10));
        assert_eq!(donner(&mut e, &reponse(rendu, m[6], etat, if genre == 0x62 { &[0x3b, 0] } else { &[] })), Suite::EnCours);
    }
    let m = emis(&mut e);
    assert_eq!((m[0], &m[10..]), (0x6f, &[0, 0xa4, 4, 0, 1, 9][..]));
    assert_eq!(donner(&mut e, &reponse(0x80, m[6], 0, &[0x90, 0])), Suite::Finie(2));
}

#[test]
fn cartes_hostiles() {
    let essais: [(fn(u8) -> Vec<u8>, Motif); 8] = [
        (|r| reponse(0x81, r, 0, &[0x90, 0]), Motif::Trame),
        (|r| reponse(0x80, r, 0x40, &[]), Motif::Refus),
        (|r| reponse(0x80, r, 0, &[0x90]), Motif::Trame),
        (|r| { let mut m = reponse(0x80, r, 0, &[0x90, 0]); m[9] = 1; m }, Motif::Trame),
        (|r| { let mut m = reponse(0x80, r, 0, &[0x90, 0]); m[5] = 1; m }, Motif::Trame),
        (|r| { let mut m = reponse(0x80, r, 0, &[0x90, 0]); m[4] = 0xff; m }, Motif::Trame),
        (|r| { let mut m = reponse(0x80, r, 0, &[0x90, 0]); m.push(0); m }, Motif::Trame),
        (|r| reponse(0x80, r, 0, &[0; 9])[..9].to_vec(), Motif::Trame),
    ];
    for (n, (m, motif)) in essais.into_iter().enumerate() {
        let mut e = Echange::neuf();
        commencer(&mut e, &[0, 1, 2, 3]);
        let rang = emis(&mut e)[6];
        assert_eq!(donner(&mut e, &m(rang)), Suite::Echec(motif), "essai {n}");
        assert!(!e.en_cours());
    }
    // Plus long que tout message admis, sans jamais finir.
    let mut e = Echange::neuf();
    commencer(&mut e, &[0, 1, 2, 3]);
    let rang = emis(&mut e)[6];
    let mut m = reponse(0x80, rang, 0, &[]);
    (m[1], m[2]) = (2, 1);
    m.resize(64, 0);
    let mut s = e.recevoir(&m, false);
    for _ in 0..8 {
        if s != Suite::EnCours {
            break;
        }
        s = e.recevoir(&[0; 64], false);
    }
    assert_eq!(s, Suite::Echec(Motif::Trame));
}

#[test]
fn cle_sans_carte() {
    let mut e = Echange::neuf();
    assert!(e.commencer(6, |b| {
        b.copy_from_slice(&[0, 0x20, 0, 0x80, 1, 0x31]);
        true
    }));
    assert_eq!(e.absente(), 2);
    assert_eq!(e.reponse(), [0x6a, 0x82]);
    assert!(!e.en_cours());
    assert_eq!(e.a_emettre(&mut [0; MESSAGE_MAX]), 0);
}
