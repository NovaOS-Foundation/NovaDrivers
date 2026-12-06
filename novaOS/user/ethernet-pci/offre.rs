// SPDX-License-Identifier: MIT
//! Vérification privée côté courtier. L'adresse de base et le crédit viennent
//! du bail du canal. L'appelant verrouille ce bail jusqu'au dépôt ou au refus.
use super::{
    geometrie::{ENTREES, TAMPON},
    registres,
    selection::Profil,
    silicium,
};

pub fn verifier(
    p: Profil,
    tx: bool,
    base: u64,
    compteur: u64,
    mtu_trame: usize,
    b: &[u8],
) -> Option<u8> {
    if b.len() != 36 || b[0] != if tx { 3 } else { 4 } || base == 0 || base % TAMPON as u64 != 0 {
        return None;
    }
    let i = u8::try_from(compteur % ENTREES as u64).ok()?;
    let n = u16::from_le_bytes([b[34], b[35]]);
    if (tx && !(60..=mtu_trame.min(TAMPON)).contains(&usize::from(n))) || (!tx && n != 0) {
        return None;
    }
    let a = base.checked_add(u64::from(i) * TAMPON as u64)?;
    a.checked_add(TAMPON as u64)?;
    let d = if tx {
        silicium::decrire_tx(p, a, n)
    } else {
        silicium::decrire_rx(a)
    };
    let w = registres::producteur(p, tx, i);
    (b[1] == i
        && b[2..10] == compteur.checked_add(1)?.to_le_bytes()
        && b[10] == if !tx && p == Profil::AlxB0 { 8 } else { 16 }
        && b[11..27] == d
        && b[27..29] == w.offset.to_le_bytes()
        && b[29] == w.bits
        && b[30..34] == w.valeur.to_le_bytes())
    .then_some(i)
}

/// Après la première étape d'arrêt seuls les messages de retrait sont recevables.
pub fn permis(arret: usize, op: u8) -> bool {
    arret == 0 || matches!(op, 17 | 18 | 19 | 9)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tous_les_bits_et_rejeu_au_tour_suivant() {
        for p in [Profil::AlxB0, Profil::I219Tgp, Profil::I82574L] {
            for tx in [false, true] {
                let mut b = [0u8; 36];
                b[0] = if tx { 3 } else { 4 };
                b[2] = 1;
                b[10] = if !tx && p == Profil::AlxB0 { 8 } else { 16 };
                let d = if tx {
                    b[34] = 60;
                    silicium::decrire_tx(p, 4096, 60)
                } else {
                    silicium::decrire_rx(4096)
                };
                b[11..27].copy_from_slice(&d);
                let w = registres::producteur(p, tx, 0);
                b[27..29].copy_from_slice(&w.offset.to_le_bytes());
                b[29] = w.bits;
                b[30..34].copy_from_slice(&w.valeur.to_le_bytes());
                let lire = |c, x: &[u8]| verifier(p, tx, 4096, c, 1514, x);
                assert_eq!(lire(0, &b), Some(0));
                assert_eq!(lire(256, &b), None);
                assert_eq!(lire(u64::MAX, &b), None);
                for bit in 0..288 {
                    let mut v = b;
                    v[bit / 8] ^= 1 << (bit % 8);
                    assert_eq!(lire(0, &v), None, "{p:?} bit {bit}")
                }
                for n in 0..36 {
                    assert_eq!(lire(0, &b[..n]), None)
                }
            }
        }
    }
    #[test]
    fn gel_sans_soumission_tardive() {
        for op in 0..=255 {
            assert_eq!(permis(1, op), [17, 18, 19, 9].contains(&op))
        }
    }
}
