// SPDX-License-Identifier: MIT
//! Tests hôte de l'échange CTAPHID, clé honnête puis clés hostiles.
use xhci::cle::*;

const CANAL: [u8; 4] = [1, 2, 3, 4];

fn paquet(canal: [u8; 4], suite: &[u8]) -> [u8; 64] {
    let mut p = [0; 64];
    p[..4].copy_from_slice(&canal);
    p[4..4 + suite.len()].copy_from_slice(suite);
    p
}
fn ouverture(demande: &[u8; 64], canal: [u8; 4], aptes: u8) -> [u8; 64] {
    let mut p = paquet([0xff; 4], &[0x86, 0, 17]);
    p[7..15].copy_from_slice(&demande[7..15]);
    p[15..19].copy_from_slice(&canal);
    p[19] = 2;
    p[23] = aptes;
    p
}
fn trames(cmd: u8, b: &[u8]) -> Vec<[u8; 64]> {
    let (tete, reste) = b.split_at(b.len().min(57));
    let mut v = vec![paquet(CANAL, &[&[cmd, (b.len() >> 8) as u8, b.len() as u8], tete].concat())];
    v.extend(reste.chunks(59).enumerate().map(|(i, c)| paquet(CANAL, &[&[i as u8], c].concat())));
    v
}
/// Échange arrêté juste après l'envoi de `demande`.
fn envoye(demande: &[u8]) -> (Box<Echange>, Vec<[u8; 64]>) {
    let mut e = Box::new(Echange::neuf());
    assert!(e.commencer(42, demande.len(), |b| { b.copy_from_slice(demande); true }));
    let init = e.a_emettre().unwrap();
    assert!(e.a_emettre().is_none(), "rien avant le canal");
    assert_eq!(e.recevoir(&ouverture(&init, CANAL, 4)), Suite::EnCours);
    let v = core::iter::from_fn(|| e.a_emettre()).collect();
    (e, v)
}

#[test]
fn toutes_les_longueurs() {
    for n in [1, 56, 57, 58, 116, 117, DEMANDE_MAX] {
        let d: Vec<u8> = (0..n).map(|i| i as u8 ^ 0x5a).collect();
        let (mut e, v) = envoye(&d);
        assert_eq!(v, trames(0x90, &d));
        let r: Vec<u8> = (0..2 * n).map(|i| i as u8).collect();
        assert_eq!(e.recevoir(&trames(0xbb, &[2])[0]), Suite::EnCours);
        let t = trames(0x90, &r);
        for p in &t[..t.len() - 1] {
            assert_eq!(e.recevoir(p), Suite::EnCours);
        }
        assert_eq!(e.recevoir(t.last().unwrap()), Suite::Finie(r.len()));
        assert!(e.reponse() == r && !e.en_cours());
        e.oublier();
        assert!(e.reponse().iter().all(|o| *o == 0));
    }
    let mut e = Echange::neuf();
    assert!(!e.commencer(1, 0, |_| true) && !e.commencer(1, DEMANDE_MAX + 1, |_| true) && !e.commencer(1, 1, |_| false) && !e.en_cours());
}

#[test]
fn annulation_apres_l_envoi() {
    let (mut e, _) = envoye(&[4]);
    e.annuler();
    assert_eq!(e.a_emettre(), Some(paquet(CANAL, &[0x91])));
    assert!(e.a_emettre().is_none());
    assert_eq!(e.recevoir(&trames(0x90, &[0x2d])[0]), Suite::Finie(1));
}

#[test]
fn canal_refuse() {
    for (canal, aptes, motif) in [([0xff; 4], 4, Motif::Trame), ([0; 4], 4, Motif::Trame), (CANAL, 0, Motif::SansFido2)] {
        let mut e = Echange::neuf();
        e.commencer(42, 1, |_| true);
        let i = e.a_emettre().unwrap();
        // Réponse à une autre ouverture : ignorée.
        let mut autre = ouverture(&i, CANAL, 4);
        autre[7] ^= 1;
        assert_eq!(e.recevoir(&autre), Suite::EnCours);
        assert_eq!(e.recevoir(&ouverture(&i, canal, aptes)), Suite::Echec(motif));
        assert!(!e.en_cours() && e.a_emettre().is_none());
    }
}

#[test]
fn trames_hostiles() {
    let longue = trames(0x90, &[1; 200]);
    let essais: [(Vec<[u8; 64]>, Motif); 7] = [
        (vec![trames(0xbf, &[6])[0]], Motif::Refus),
        (vec![trames(0x90, &[])[0]], Motif::Trame),
        (vec![paquet(CANAL, &[0x90, 0x10, 0x01])], Motif::Trame),
        (vec![paquet(CANAL, &[0x90, 0xff, 0xff])], Motif::Trame),
        (vec![paquet(CANAL, &[0])], Motif::Trame),
        (vec![longue[0], longue[2]], Motif::Trame),
        (vec![longue[0], longue[0]], Motif::Trame),
    ];
    for (v, motif) in essais {
        let (mut e, _) = envoye(&[4]);
        // Un autre canal ne compte pas.
        assert_eq!(e.recevoir(&paquet([9; 4], &[0x90, 0, 1, 0])), Suite::EnCours);
        let (dernier, avant) = v.split_last().unwrap();
        avant.iter().for_each(|p| assert_eq!(e.recevoir(p), Suite::EnCours));
        assert_eq!(e.recevoir(dernier), Suite::Echec(motif));
        assert_eq!(e.code(), if motif == Motif::Refus { 6 } else { 0 });
        assert_eq!(e.recevoir(&longue[1]), Suite::EnCours, "échange clos");
    }
    // Réponse avant la fin de la demande.
    let mut e = Echange::neuf();
    e.commencer(42, 100, |_| true);
    let i = e.a_emettre().unwrap();
    e.recevoir(&ouverture(&i, CANAL, 4));
    e.a_emettre();
    assert_eq!(e.recevoir(&trames(0x90, &[0])[0]), Suite::Echec(Motif::Trame));
}
