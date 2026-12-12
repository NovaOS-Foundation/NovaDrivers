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
struct Message<const N: usize = 128>([u8; N]);
fn rpc<const N: usize>(cle: u64, m: &mut Message<N>) -> Result<()> {
    let r = call(portail::PORTAL, cle, m.0.as_mut_ptr() as u64, N as u64);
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
    let echantillon = lien.vers_ouverture().ok_or(REFUSED)?;
    if matches!(config(4), 2 | 3) {
        let lien = crate::canal::Canal::new(config(15), config(14), config(14))?;
        return crate::commun::servir(lien, || Ok(Adaptateur::nouveau(cle, p, echantillon)));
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

fn soumettre(cle: u64, p: Profil, trame: &[u8]) -> Result<()> {
    if config(4) == 3 {
        envoyer::<1560>(cle, p, trame)
    } else {
        envoyer::<128>(cle, p, trame)
    }
}
fn envoyer<const N: usize>(cle: u64, p: Profil, trame: &[u8]) -> Result<()> {
    if !(60..=1514).contains(&trame.len()) || trame.len() + 40 > N {
        return Err(REFUSED);
    }
    let mut m = Message([0; N]);
    m.0[0] = 2;
    m.0[8..24].copy_from_slice(&silicium::decrire_tx(p, 0x3000, trame.len() as u16));
    m.0[24..40].copy_from_slice(&silicium::decrire_rx(0x4000));
    m.0[40..40 + trame.len()].copy_from_slice(trame);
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
    let mut dst = [0; 60];
    if recevoir::<128>(cle, p, &mut dst)? != 60 {
        return Err(REFUSED);
    }
    Ok(dst)
}
// Le bit privé invite à récolter. Seul PORTAL contrôle cause, DD et indices.
fn attendre_progres() -> Result<()> {
    let m = receive_for(config(11), 2500)?;
    if m.kind != 2 || m.len != 0 || m.aux != 1 || m.tag != 0 || m.handle != 0 || m.payload != [0; 128] {
        return Err(REFUSED);
    }
    Ok(())
}

fn recevoir<const N: usize>(cle: u64, p: Profil, dst: &mut [u8]) -> Result<usize> {
    let mut m = Message([0; N]);
    m.0[0] = 3;
    if rpc(cle, &mut m) != Err(DENIED) {
        return Err(REFUSED);
    }
    attendre_progres()?;
    rpc(cle, &mut m)?;
    let mut doublon = Message([0; N]);
    doublon.0[0] = 3;
    if rpc(cle, &mut doublon) != Err(DENIED) {
        return Err(REFUSED);
    }
    let desc = m.0[24..40].try_into().unwrap();
    let Ok(Rx::Trame(n)) = silicium::retour_rx(p, 0, desc) else {
        return Err(REFUSED);
    };
    let n = usize::from(n);
    if n > dst.len() || 40 + n > N || m.0[20] & 1 == 0 {
        return Err(REFUSED);
    }
    dst[..n].copy_from_slice(&m.0[40..40 + n]);
    Ok(n)
}

fn fermer(cle: u64) -> Result<()> {
    let mut m = Message([0; 128]);
    m.0[0] = 4;
    rpc(cle, &mut m)?;
    if rpc(cle, &mut m) != Err(REVOKED) || !matches!(receive_for(config(11), 1), Err(DENIED | REVOKED)) {
        return Err(REFUSED);
    }
    Ok(())
}

// Un descripteur TX et un descripteur RX sont délégués dans ce profil de banc.
// La confirmation visible du coupon exige les DD matériels des deux anneaux.
enum Transfert {
    Libre,
    Prepare(usize, usize),
    EnVol(usize),
    Recu(usize),
    Rendu,
}
struct Adaptateur {
    tampon: [u8; crate::canal::FRAME],
    echantillon: u64,
    cle: u64,
    profil: Profil,
    transfert: Transfert,
}
impl Adaptateur {
    fn nouveau(cle: u64, profil: Profil, echantillon: u64) -> Self {
        Self {
            echantillon,
            cle,
            profil,
            transfert: Transfert::Libre,
            tampon: [0; crate::canal::FRAME],
        }
    }
}
impl crate::commun::Backend for Adaptateur {
    // Un seul crédit physique. Ne pas réarmer lors de la restitution du lot.
    fn maximum_rx(&self) -> usize {
        1
    }
    fn lien_ouverture(&self) -> u64 {
        self.echantillon
    }
    fn preparer(&mut self, coupon: usize, frame: &[u8]) -> Result<()> {
        let libre = matches!(self.transfert, Transfert::Libre)
            || (config(4) == 3 && matches!(self.transfert, Transfert::Rendu));
        if !libre || coupon >= crate::backend::CREDITS {
            return Err(REFUSED);
        }
        self.tampon
            .get_mut(..frame.len())
            .ok_or(REFUSED)?
            .copy_from_slice(frame);
        self.transfert = Transfert::Prepare(coupon, frame.len());
        Ok(())
    }
    fn publier(&mut self, n: usize) -> Result<()> {
        let Transfert::Prepare(coupon, taille) = self.transfert else {
            return Err(REFUSED);
        };
        if n != 1 {
            return Err(REFUSED);
        }
        soumettre(self.cle, self.profil, &self.tampon[..taille])?;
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
        if config(4) == 3 {
            let mut m = Message([0; 1560]);
            m.0[0] = 3;
            attendre_progres()?;
            rpc(self.cle, &mut m)?;
            if m.0[20] & 15 != 1 {
                return Err(REFUSED);
            }
            self.transfert = Transfert::Rendu;
        } else {
            let taille = recevoir::<128>(self.cle, self.profil, &mut self.tampon)?;
            self.transfert = Transfert::Recu(taille);
        }
        Ok(1 << coupon)
    }
    fn recevoir(&mut self, dst: &mut [u8; crate::canal::FRAME]) -> Result<Option<usize>> {
        if config(4) == 3 {
            let mut m = Message([0; 1560]);
            m.0[0] = 6;
            rpc(self.cle, &mut m)?;
            if m.0 == [0; 1560] {
                return Ok(None);
            }
            let Ok(Rx::Trame(n)) =
                silicium::retour_rx(self.profil, 0, m.0[24..40].try_into().unwrap())
            else {
                return Err(REFUSED);
            };
            let n = usize::from(n);
            if n > dst.len() || 40 + n > m.0.len() {
                return Err(REFUSED);
            }
            dst[..n].copy_from_slice(&m.0[40..40 + n]);
            return Ok(Some(n));
        }
        let Transfert::Recu(taille) = self.transfert else {
            return Ok(None);
        };
        dst[..taille].copy_from_slice(&self.tampon[..taille]);
        self.transfert = Transfert::Rendu;
        Ok(Some(taille))
    }
    fn fermer(self) -> Result<()> {
        if !matches!(self.transfert, Transfert::Rendu) {
            return Err(REFUSED);
        }
        fermer(self.cle)
    }
}

#[test]
fn echantillon_82574_sans_elargir_les_modes_admis() {
    use crate::commun::Backend;

    let p = Profil::I82574L;
    for (statut, mot) in [
        (0x02, 20),
        (0x03, 21),
        (0x42, 200),
        (0x43, 201),
        (0x83, 2001),
    ] {
        let lien = silicium::lien(p, [0x24; 2], statut).unwrap();
        let port = Adaptateur::nouveau(1, p, lien.vers_ouverture().unwrap());
        assert_eq!(port.lien_ouverture(), mot);
    }
    assert!(silicium::lien(p, [0x24; 2], 0x82).is_err());
    assert!(silicium::lien(p, [0x24; 2], 0xc3).is_err());
}
