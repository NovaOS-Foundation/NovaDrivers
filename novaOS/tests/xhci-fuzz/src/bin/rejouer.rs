// SPDX-License-Identifier: MIT
//! Rejoue des entrées (fichiers), ou `--alea N` entrées tirées au hasard, et dit ce qu'elles
//! atteignent. `--cible NOM` (pilote par défaut). `--bavard` montre les faits du noyau.
use xhci_fuzz::monde;
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    monde::parler(a.iter().any(|x| x == "--bavard"));
    let cible = a.iter().position(|x| x == "--cible").map_or("pilote", |p| &a[p + 1]);
    if let Some(p) = a.iter().position(|x| x == "--alea") {
        let n: u64 = a[p + 1].parse().unwrap();
        let depart: u64 = a.get(p + 2).and_then(|x| x.parse().ok()).unwrap_or(0);
        let mut total = [0u64; 12];
        let (mut gel, mut duree) = ((0, 0), (0, 0));
        for g in depart..depart + n {
            let mut s = g.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut r = || {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                (s >> 24) as u8
            };
            let l = 20 + r() as usize * 3;
            let sage = r();
            let d: Vec<u8> = (0..l).map(|i| if i & 1 == 0 && r() < sage { r() % 200 } else { r() }).collect();
            std::fs::write("derniere-entree", &d).unwrap();
            let Some(b) = xhci_fuzz::jouer(cible, &d) else { continue };
            for (t, v) in total.iter_mut().zip([b.claviers_admis, b.frappes, b.ouvertures as u32, b.comptes_ecrits, b.fichiers_lus, b.fichiers_ecrits, b.journaux, b.echanges, b.reconnus, b.hubs]) {
                *t += v as u64;
            }
            gel = gel.max((b.gel_ms, g));
            duree = duree.max((b.duree_ms, g));
        }
        println!("accords frappes ouvertures comptes lus ecrits journaux echanges reconnus hubs : {total:?}\ngel max {gel:?} ms, durée max {duree:?} ms");
        return;
    }
    for f in a.iter().filter(|x| !x.starts_with("--") && *x != cible) {
        println!("{f} : {:?}", xhci_fuzz::jouer(cible, &std::fs::read(f).unwrap()));
    }
}
