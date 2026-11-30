use ethernet_pci::{
    domaine::{Carte, Region, Sens::*},
    port::Port,
    selection::Profil,
};
use ethernet_v1::Binding;
pub const LOCAL: [u8; 6] = [2, 0, 0, 0, 0, 1];
pub const PAIR: [u8; 6] = [2, 0, 0, 0, 0, 2];
pub fn bail() -> Binding {
    Binding {
        boot: *b"PCI-Test-Session",
        port: 1,
        owner: 3,
        channel: 4,
        incarnation: 5,
        epoch: 6,
    }
}
pub fn carte(p: Profil) -> Carte {
    let alx = p == Profil::AlxB0;
    let ring = if alx { Lire } else { DescripteurMixte };
    let r = |base, pages, sens| Region { base, pages, sens };
    Carte {
        tx: r(4096, 1, ring),
        rx: r(8192, 1, ring),
        retours: alx.then(|| r(12288, 1, Ecrire)),
        donnees_tx: r(0x10_0000, 128, Lire),
        donnees_rx: r(0x20_0000, 128, Ecrire),
    }
}
pub fn port_neuf(p: Profil) -> Port {
    Port::ouvrir(p, bail(), carte(p), LOCAL, PAIR, 0x88b5).unwrap()
}
pub fn port(p: Profil) -> Port {
    let mut d = port_neuf(p);
    for etape in 0..=10 {
        assert_eq!(
            d.configuration_anneaux(bail(), etape).unwrap().is_none(),
            etape == 10
        );
    }
    d
}
pub fn trame(tx: bool, n: usize, seq: u16) -> Vec<u8> {
    let mut t = vec![0; n];
    let (a, b) = if tx { (LOCAL, PAIR) } else { (PAIR, LOCAL) };
    t[..6].copy_from_slice(&b);
    t[6..12].copy_from_slice(&a);
    t[12..14].copy_from_slice(&[0x88, 0xb5]);
    for (i, v) in t[14..].iter_mut().enumerate() {
        *v = (i as u8).wrapping_add(seq as u8);
    }
    t
}
