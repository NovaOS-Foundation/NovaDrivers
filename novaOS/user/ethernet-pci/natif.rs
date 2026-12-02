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
    if r.status != OK {
        return Err(r.status);
    }
    if r.value != m.0.len() as u64 {
        return Err(REFUSED);
    }
    Ok(())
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
    let silicium::Lien::Actif { mbits, duplex }=lien else {
        return Err(REFUSED);
    };
    if config(4) == 2 {
        let lien = crate::canal::Canal::new(config(15), config(14), config(14))?;
        return crate::commun::servir(lien, || Ok(Adaptateur::nouveau(cle, p, mbits, duplex)));
    }
    let mut trame = [0u8; 60];
    trame[..6].copy_from_slice(&pair);
    trame[6..12].copy_from_slice(&station);
    trame[12..18].copy_from_slice(b"\x88\xb5NVT1");
    trame[18..26].copy_from_slice(&config(2).to_le_bytes());
    trame[26..34].copy_from_slice(&config(3).to_le_bytes());
    soumettre(cle, p, &trame)?;
    if config(4) == 1 {
        // Injection de qualification dans la VM uniquement : disparition du
        // pilote après sa première soumission, sans appel de fermeture.
        unsafe {
            core::arch::asm!("ud2", options(noreturn));
        }
    }
    let retour = collecter(cle, p)?;
    if retour[..6] != station
        || retour[6..12] != pair
        || retour[12..14] != trame[12..14]
        || &retour[14..18] != b"NVR1"
        || retour[18..] != trame[18..]
    {
        return Err(REFUSED);
    }
    fermer(cle)
}

fn soumettre(cle: u64, p: Profil, trame: &[u8; 60]) -> Result<()> {
    let mut m = Message([0; 128]);
    m.0[0] = 2;
    m.0[8..24].copy_from_slice(&silicium::decrire_tx(p, 0x3000, 60));
    m.0[24..40].copy_from_slice(&silicium::decrire_rx(0x4000));
    m.0[40..100].copy_from_slice(trame);
    // Le courtier doit refuser un descripteur dirigé hors du bail avant BME.
    m.0[10] = 1;
    if rpc(cle, &mut m) != Err(DENIED) {
        return Err(REFUSED);
    }
    m.0[10] = 0;
    rpc(cle, &mut m)?;
    Ok(())
}

fn collecter(cle: u64, p: Profil) -> Result<[u8; 60]> {
    let mut m = Message([0; 128]);
    m.0[0] = 3;
    rpc(cle, &mut m)?;
    let desc = m.0[24..40].try_into().unwrap();
    if silicium::retour_rx(p, 0, desc) != Ok(Rx::Trame(60)) || m.0[20] & 1 == 0 {
        return Err(REFUSED);
    }
    Ok(m.0[40..100].try_into().unwrap())
}

fn fermer(cle: u64) -> Result<()> {
    let mut m = Message([0; 128]);
    m.0[0] = 4;
    rpc(cle, &mut m)?;
    if rpc(cle, &mut m) != Err(REVOKED) {
        return Err(REFUSED);
    }
    Ok(())
}

// Un descripteur TX et un descripteur RX sont délégués dans ce profil de banc.
// La confirmation visible du coupon exige les DD matériels des deux anneaux.
enum Transfert {
    Libre,
    Prepare(usize, [u8; 60]),
    EnVol(usize),
    Recu([u8; 60]),
    Rendu,
}
struct Adaptateur {
    vitesse:u16,
    duplex:bool,
    cle: u64,
    profil: Profil,
    transfert: Transfert,
}
impl Adaptateur {
    fn nouveau(cle: u64, profil: Profil, vitesse:u16, duplex:bool) -> Self {
        Self {
            vitesse, duplex,
            cle,
            profil,
            transfert: Transfert::Libre,
        }
    }
}
impl crate::commun::Backend for Adaptateur {
    fn lien_ouverture(&self)->u64 {u64::from(self.vitesse)<<1 | u64::from(self.duplex)}
    fn preparer(&mut self, coupon: usize, frame: &[u8]) -> Result<()> {
        if !matches!(self.transfert, Transfert::Libre) || coupon >= crate::backend::CREDITS {
            return Err(REFUSED);
        }
        self.transfert = Transfert::Prepare(coupon, frame.try_into().map_err(|_| REFUSED)?);
        Ok(())
    }
    fn publier(&mut self, n: usize) -> Result<()> {
        let Transfert::Prepare(coupon, frame) = self.transfert else {
            return Err(REFUSED);
        };
        if n != 1 {
            return Err(REFUSED);
        }
        soumettre(self.cle, self.profil, &frame)?;
        self.transfert = Transfert::EnVol(coupon);
        Ok(())
    }
    fn completions(&mut self, n: usize) -> Result<u8> {
        if n != 1 {
            return Err(REFUSED);
        }
        let Transfert::EnVol(coupon) = self.transfert else {
            return Ok(0);
        };
        self.transfert = Transfert::Recu(collecter(self.cle, self.profil)?);
        Ok(1 << coupon)
    }
    fn recevoir(&mut self, dst: &mut [u8; crate::canal::FRAME]) -> Result<Option<usize>> {
        let Transfert::Recu(frame) = self.transfert else {
            return Ok(None);
        };
        dst[..60].copy_from_slice(&frame);
        self.transfert = Transfert::Rendu;
        Ok(Some(60))
    }
    fn fermer(self) -> Result<()> {
        if !matches!(self.transfert, Transfert::Rendu) {
            return Err(REFUSED);
        }
        fermer(self.cle)
    }
}
