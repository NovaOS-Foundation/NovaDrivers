// SPDX-License-Identifier: MIT
//! Pilote en espace utilisateur. Le courtier possède les DMA, barrières, doorbells et IRQ.
//! Une proposition remise au courtier est en vol jusqu'à preuve de complétion.
use super::{
    domaine::Carte,
    geometrie::TAMPON,
    selection::Profil,
    silicium::{self, Erreur, Irq, Lien, Rx},
};
use ethernet_v1::{
    Binding,
    wire::{FRAME, LIMIT},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Etat {
    Preparation,
    Actif,
    Retire,
    Quarantaine,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Descripteur {
    pub index: u8,
    pub serie: u64,
    pub octets: [u8; 16],
    pub longueur: u8,
}

pub struct Port {
    profil: Profil,
    configuration: usize,
    bail: Binding,
    carte: Carte,
    station: [u8; 6],
    pair: [u8; 6],
    ethertype: u16,
    pub etat: Etat,
    pub lien: Lien,
    prod_tx: u64,
    cons_tx: u64,
    coupons: [u8; LIMIT],
    longueurs: [u16; LIMIT],
    cons_rx: u64,
    prod_rx: u64,
}

impl Port {
    pub fn ouvrir(
        profil: Profil,
        bail: Binding,
        carte: Carte,
        station: [u8; 6],
        pair: [u8; 6],
        ethertype: u16,
    ) -> Result<Self, Erreur> {
        carte.verifier(profil)?;
        if bail.boot == [0; 16]
            || [
                bail.port,
                bail.owner,
                bail.incarnation,
                bail.channel,
                bail.epoch,
            ]
            .contains(&0)
        {
            return Err(Erreur::Liaison);
        }
        let unicast = |m: [u8; 6]| m != [0; 6] && m[0] & 1 == 0;
        if !unicast(station)
            || !unicast(pair)
            || pair == station
            || !matches!(ethertype, 0x0800 | 0x0806 | 0x86dd | 0x88b5)
        {
            return Err(Erreur::Filtre);
        }
        Ok(Self {
            profil,
            bail,
            carte,
            station,
            pair,
            ethertype,
            configuration: 0,
            etat: Etat::Preparation,
            lien: Lien::Coupe,
            prod_tx: 0,
            cons_tx: 0,
            coupons: [0; LIMIT],
            longueurs: [0; LIMIT],
            cons_rx: 0,
            prod_rx: 0,
        })
    }

    pub fn configuration_anneaux(
        &mut self,
        bail: Binding,
        etape: usize,
    ) -> Result<Option<super::registres::Ecriture>, Erreur> {
        if bail != self.bail {
            return Err(Erreur::Liaison);
        }
        if self.etat != Etat::Preparation || self.configuration != etape {
            return Err(Erreur::Etat);
        }
        let ecriture = super::registres::bases(self.profil, &self.carte, etape)?;
        if ecriture.is_some() {
            self.configuration += 1;
        } else {
            self.etat = Etat::Actif;
        }
        Ok(ecriture)
    }
    fn actif(&self, bail: Binding) -> Result<(), Erreur> {
        if self.bail != bail {
            return Err(Erreur::Liaison);
        }
        if self.etat != Etat::Actif {
            return Err(Erreur::Etat);
        }
        Ok(())
    }
    fn incertain<T>(&mut self) -> Result<T, Erreur> {
        self.etat = Etat::Quarantaine;
        Err(Erreur::Quarantaine)
    }
    fn filtre(&self, trame: &[u8], tx: bool) -> bool {
        let (src, dst) = if tx {
            (self.station, self.pair)
        } else {
            (self.pair, self.station)
        };
        (14..=FRAME).contains(&trame.len())
            && trame[..6] == dst
            && trame[6..12] == src
            && trame[12..14] == self.ethertype.to_be_bytes()
    }

    pub fn lien(&mut self, bail: Binding, bmsr: [u16; 2], resolu: u32) -> Result<Lien, Erreur> {
        self.actif(bail)?;
        self.lien = Lien::Coupe;
        self.lien = silicium::lien(self.profil, bmsr, resolu)?;
        Ok(self.lien)
    }

    pub fn emettre(
        &mut self,
        bail: Binding,
        coupon: u8,
        trame: &[u8],
        tampon: &mut [u8],
    ) -> Result<Descripteur, Erreur> {
        self.actif(bail)?;
        if !matches!(self.lien, Lien::Actif { .. }) {
            return Err(Erreur::Etat);
        }
        if !self.filtre(trame, true) {
            return Err(Erreur::Filtre);
        }
        let n = trame.len().max(60);
        if tampon.len() < n || usize::from(coupon) >= LIMIT {
            return Err(Erreur::Taille);
        }
        let occupes = self.prod_tx - self.cons_tx;
        if occupes == LIMIT as u64 {
            return Err(Erreur::Plein);
        }
        if (0..occupes)
            .any(|i| self.coupons[((self.cons_tx + i) % LIMIT as u64) as usize] == coupon)
        {
            return Err(Erreur::Etat);
        }
        let serie = self.prod_tx.checked_add(1).ok_or(Erreur::Etat)?;
        let index = self.prod_tx as u8;
        tampon[..trame.len()].copy_from_slice(trame);
        tampon[trame.len()..n].fill(0);
        let adresse = self.carte.donnees_tx.base + u64::from(index) * TAMPON as u64;
        self.coupons[usize::from(index) % LIMIT] = coupon;
        self.longueurs[usize::from(index) % LIMIT] = n as u16;
        self.prod_tx = serie;
        Ok(Descripteur {
            index,
            serie,
            octets: silicium::decrire_tx(self.profil, adresse, n as u16),
            longueur: 16,
        })
    }

    fn confirmer(&mut self, nombre: u8) -> Result<u8, Erreur> {
        if u64::from(nombre) > self.prod_tx - self.cons_tx {
            return self.incertain();
        }
        let mut rendus = 0;
        for _ in 0..nombre {
            rendus |= 1 << self.coupons[(self.cons_tx % LIMIT as u64) as usize];
            self.cons_tx += 1;
        }
        Ok(rendus)
    }
    pub fn cons_alx(&mut self, bail: Binding, prochain: u16, serie: u64) -> Result<u8, Erreur> {
        self.actif(bail)?;
        if self.profil != Profil::AlxB0 {
            return Err(Erreur::Etat);
        }
        let Ok(next) = u8::try_from(prochain) else {
            return self.incertain();
        };
        if serie < self.cons_tx || serie > self.prod_tx || next != serie as u8 {
            return self.incertain();
        }
        self.confirmer((serie - self.cons_tx) as u8)
    }
    /// Le courtier fournit une copie du descripteur attendu après barrière d'acquisition.
    pub fn dd_intel(
        &mut self,
        bail: Binding,
        index: u8,
        serie: u64,
        descripteur: &[u8; 16],
    ) -> Result<u8, Erreur> {
        self.actif(bail)?;
        if self.profil.famille() != super::selection::Famille::E1000e {
            return Err(Erreur::Etat);
        }
        if self.cons_tx.checked_add(1) != Some(serie)
            || serie > self.prod_tx
            || index != self.cons_tx as u8
        {
            return self.incertain();
        }
        if descripteur[12] & 1 == 0 {
            return Ok(0);
        }
        let addr = self.carte.donnees_tx.base + u64::from(index) * TAMPON as u64;
        let mut attendu = silicium::decrire_tx(
            self.profil,
            addr,
            self.longueurs[usize::from(index) % LIMIT],
        );
        attendu[12] = 1;
        if descripteur != &attendu {
            return self.incertain();
        }
        self.confirmer(1)
    }
    pub fn preter_rx(&mut self, bail: Binding) -> Result<Descripteur, Erreur> {
        self.actif(bail)?;
        let index = self.prod_rx as u8;
        let serie = self.prod_rx.checked_add(1).ok_or(Erreur::Etat)?;
        if self.prod_rx - self.cons_rx == u64::from(u8::MAX) {
            return Err(Erreur::Plein);
        }
        let adresse = self.carte.donnees_rx.base + u64::from(index) * TAMPON as u64;
        self.prod_rx = serie;
        Ok(Descripteur {
            index,
            serie,
            octets: silicium::decrire_rx(adresse),
            longueur: if self.profil == Profil::AlxB0 { 8 } else { 16 },
        })
    }
    pub fn recevoir(
        &mut self,
        bail: Binding,
        index: u8,
        serie: u64,
        desc: &[u8; 16],
        copie: &[u8],
    ) -> Result<Rx, Erreur> {
        self.actif(bail)?;
        if self.cons_rx.checked_add(1) != Some(serie)
            || serie > self.prod_rx
            || index != self.cons_rx as u8
        {
            return self.incertain();
        }
        let Ok(rx) = silicium::retour_rx(self.profil, index, desc) else {
            return self.incertain();
        };
        if rx == Rx::Attente {
            return Ok(rx);
        }
        if self.cons_rx == self.prod_rx {
            return self.incertain();
        }
        self.cons_rx += 1;
        if let Rx::Trame(n) = rx {
            if copie.len() != n {
                return self.incertain();
            }
            if !self.filtre(copie, false) {
                return Ok(Rx::Rejet);
            }
        }
        Ok(rx)
    }
    pub fn irq(&mut self, bail: Binding, cause: u32) -> Result<Irq, Erreur> {
        self.actif(bail)?;
        let Ok(irq) = silicium::interruption(self.profil, cause) else {
            return self.incertain();
        };
        if irq.lien {
            self.lien = Lien::Negociation;
        }
        Ok(irq)
    }
    /// Consomme le port sans solder un prêt. Le courtier compare les
    /// deux compteurs absolus avec son propre registre après révocation.
    pub fn sceller_rx(self, bail: Binding) -> Option<[u64; 2]> {
        (self.bail == bail
            && self.etat == Etat::Actif
            && self.prod_tx == self.cons_tx
            && self.prod_rx.checked_sub(self.cons_rx)? <= u64::from(u8::MAX))
        .then_some([self.cons_rx, self.prod_rx])
    }

    /// Ferme définitivement les entrées. Le retour des mappings appartient au gestionnaire.
    pub fn retirer(&mut self, bail: Binding) -> Result<Etat, Erreur> {
        if bail != self.bail {
            return Err(Erreur::Liaison);
        }
        if self.etat != Etat::Quarantaine {
            self.etat = if self.prod_rx == self.cons_rx && self.prod_tx == self.cons_tx {
                Etat::Retire
            } else {
                Etat::Quarantaine
            };
        }
        Ok(self.etat)
    }
}
