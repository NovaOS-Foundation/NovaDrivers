// SPDX-License-Identifier: MIT
//! Client du courtier matériel 82574L. Les opérations travaillent sur
//! des copies CPU. Aucun registre, cadre épinglé ou numéro de vecteur en Ring 3.
use super::runtime::*;
use ethernet_pci::{
    selection::{self, Profil, Selection},
    silicium::{self, Rx},
};
#[path = "../../abi/generated/block.rs"]
mod portail;
#[repr(C, align(8))]
struct Message([u8; 128]);
fn rpc(cle: u64, m: &mut Message) -> Result<()> {
    let r = call(portail::PORTAL, cle, m.0.as_mut_ptr() as u64, 128);
    if r.status == OK && r.value == 128 {
        Ok(())
    } else {
        Err(r.status)
    }
}
pub(super) fn executer() -> Result<()> {
    let cle = config(1);
    let mut m = Message([0; 128]);
    m.0[0] = 1;
    rpc(cle, &mut m)?;
    let id = u32::from_le_bytes(m.0[4..8].try_into().unwrap());
    let classe = u32::from_le_bytes(m.0[8..12].try_into().unwrap());
    let Selection::Modele(p) = selection::choisir(classe, id as u16, (id >> 16) as u16, m.0[1])
    else {
        return Err(REFUSED);
    };
    if p != Profil::I82574L {
        return Err(REFUSED);
    }
    let station = silicium::station(
        p,
        u32::from_le_bytes(m.0[12..16].try_into().unwrap()),
        u32::from_le_bytes(m.0[16..20].try_into().unwrap()),
    )
    .map_err(|_| REFUSED)?;
    let pair: [u8; 6] = m.0[20..26].try_into().unwrap();
    let registre = |message: &Message, off: usize, indice| {
        let mot = u32::from_le_bytes(message.0[off..off + 4].try_into().unwrap());
        ethernet_pci::phy::donnee_lue(p, indice, mot)
            .map_err(|_| REFUSED)?
            .ok_or(REFUSED)
    };
    let commande = ethernet_pci::phy::relancer(
        p,
        registre(&m, 32, 0)?,
        registre(&m, 36, 4)?,
        registre(&m, 40, 9)?,
    )
    .map_err(|_| REFUSED)?;
    m.0 = [0; 128];
    m.0[0] = 5;
    m.0[4..8].copy_from_slice(&commande.to_le_bytes());
    rpc(cle, &mut m)?;
    let lien = silicium::lien(
        p,
        [registre(&m, 4, 1)?, registre(&m, 8, 1)?],
        u32::from_le_bytes(m.0[12..16].try_into().unwrap()),
    )
    .map_err(|_| REFUSED)?;
    if !matches!(lien, silicium::Lien::Actif { .. }) {
        return Err(REFUSED);
    }
    let mut trame = [0u8; 60];
    trame[..6].copy_from_slice(&pair);
    trame[6..12].copy_from_slice(&station);
    trame[12..18].copy_from_slice(b"\x88\xb5NVT1");
    trame[18..26].copy_from_slice(&config(2).to_le_bytes());
    trame[26..34].copy_from_slice(&config(3).to_le_bytes());
    m.0 = [0; 128];
    m.0[0] = 2;
    m.0[8..24].copy_from_slice(&silicium::decrire_tx(p, 0x3000, 60));
    m.0[24..40].copy_from_slice(&silicium::decrire_rx(0x4000));
    m.0[40..100].copy_from_slice(&trame);
    // Le courtier doit refuser un descripteur dirigé hors du bail avant BME.
    m.0[10] = 1;
    if rpc(cle, &mut m) != Err(DENIED) {
        return Err(REFUSED);
    }
    m.0[10] = 0;
    rpc(cle, &mut m)?;
    if config(4) == 1 {
        // Injection de qualification dans la VM uniquement : disparition du
        // pilote après sa première soumission, sans appel de fermeture.
        unsafe {
            core::arch::asm!("ud2", options(noreturn));
        }
    }
    m.0 = [0; 128];
    m.0[0] = 3;
    rpc(cle, &mut m)?;
    let desc: &[u8; 16] = m.0[24..40].try_into().unwrap();
    let rx = silicium::retour_rx(p, 0, desc).map_err(|_| REFUSED)?;
    if !matches!(rx, Rx::Trame(60))
        || m.0[20] & 1 == 0
        || m.0[40..46] != station
        || m.0[46..52] != pair
        || m.0[52..54] != trame[12..14]
        || &m.0[54..58] != b"NVR1"
        || m.0[58..100] != trame[18..]
    {
        return Err(REFUSED);
    }
    m.0 = [0; 128];
    m.0[0] = 4;
    rpc(cle, &mut m)?;
    if rpc(cle, &mut m) != Err(REVOKED) {
        return Err(REFUSED);
    }
    Ok(())
}
