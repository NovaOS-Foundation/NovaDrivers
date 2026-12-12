// SPDX-License-Identifier: MIT
//! Pilote en espace utilisateur. Le courtier possède les DMA, barrières, doorbells et IRQ.
//! Une proposition remise au courtier est en vol jusqu'à preuve de complétion.
use super::{
    domaine::Carte,
    geometrie::TAMPON,
    selection::Profil,
    silicium::{self, Erreur, Irq, Lien, Rx},
};
use ethernet_v1::{Binding, wire::LIMIT};
#[cfg(any(test, not(oem_novanet_ram)))]
use ethernet_v1::wire::FRAME;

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

#[cfg(all(oem_autonome_ram, not(oem_novanet_ram)))]
compile_error!("La réception autonome exige le profil privé OEM NovaNet RAM");

#[cfg(all(
    oem_novanet_ram,
    any(
        not(all(oem_ram, oem_auto_ram)),
        net2_ram, net3_ram, net4_ram, vitesses_ram, renegociation_ram,
        all(target_os = "none", not(target_arch = "x86_64"))
    )
))]
compile_error!("Le dialogue OEM NovaNet exige le seul profil OEM automatique RAM Q35");

#[cfg(oem_novanet_ram)]
use super::silicium::novanet;
#[cfg(oem_novanet_ram)]
pub use super::silicium::trame_oem;

pub struct Port {
    #[cfg(oem_novanet_ram)]
    reseau_oem: Option<fn(&[u8], bool) -> bool>,
    #[cfg(oem_novanet_ram)]
    confirme_oem: bool,
    #[cfg(net2_ram)]
    reseau_ram: Option<fn(&[u8], bool) -> bool>,
    // None avant accord. Après coupure, Some(Coupe) interdit de reprendre ce bail.
    #[cfg(any(oem_auto_ram, all(net2_ram, net4_ram, vitesses_ram)))]
    automatique: Option<Lien>,
    // Le numéro de configuration est propre au lien, jamais au bail.
    #[cfg(renegociation_ram)]
    generation_lien: u64,
    #[cfg(renegociation_ram)]
    capacites_lien: [u16; 2],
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
            #[cfg(oem_novanet_ram)]
            reseau_oem: None,
            #[cfg(oem_novanet_ram)]
            confirme_oem: false,
            #[cfg(net2_ram)]
            reseau_ram: None,
            #[cfg(any(oem_auto_ram, all(net2_ram, net4_ram, vitesses_ram)))]
            automatique: None,
            #[cfg(renegociation_ram)]
            generation_lien: 0,
            #[cfg(renegociation_ram)]
            capacites_lien: [0; 2],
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

    /// Le superviseur choisit cet acteur isolé et fournit le bail avant le
    /// premier dépôt. Le décodeur NovaNet est lié statiquement à l'acteur.
    /// Son veto s'ajoute à la politique du Port sans conférer de droit.
    #[cfg(oem_novanet_ram)]
    pub fn reseau_oem(
        &mut self,
        b: Binding,
        verifier: fn(&[u8], bool) -> bool,
    ) -> Result<(), Erreur> {
        if self.bail != b
            || b.boot == *b"NET2-ISOLATION01"
            || self.etat != Etat::Preparation
            || self.configuration != 0
            || self.reseau_oem.is_some()
            || !matches!(self.profil, Profil::I219Tgp | Profil::AlxB0)
            || self.station != novanet::STATION
            || self.pair != novanet::PAIR
            || self.ethertype != 0x0800
        {
            return Err(Erreur::Liaison);
        }
        self.reseau_oem = Some(verifier);
        Ok(())
    }

    /// Confirmation locale après le succès PORTAL de l'opération 6. Le
    /// courtier conserve sa propre décision d'armement et son contrôle du bail.
    #[cfg(oem_novanet_ram)]
    pub fn confirmer_oem(&mut self, b: Binding, lien: Lien) -> Result<(), Erreur> {
        self.actif(b)?;
        if self.confirme_oem
            || self.configuration != 10
            || self.reseau_oem.is_none()
            || self.automatique != Some(lien)
            || self.lien != lien
            || !matches!(lien, Lien::Actif { duplex: true, .. })
        {
            return Err(Erreur::Etat);
        }
        self.confirme_oem = true;
        Ok(())
    }

    /// Lot privé des deux profils isolés. Le courtier vérifie ses propres
    /// propositions. Son retour IPC complet conditionne seulement l'état
    /// local du port. Il ne prouve ni drainage ni exécution sur silicium.
    pub fn soumettre_anneaux(
        &mut self,
        bail: Binding,
        transmettre: impl FnOnce(&[super::registres::Ecriture; 10]) -> bool,
    ) -> Result<(), Erreur> {
        if bail != self.bail {
            return Err(Erreur::Liaison);
        }
        if self.etat != Etat::Preparation
            || self.configuration != 0
            || !matches!(self.profil, Profil::I219Tgp | Profil::AlxB0)
        {
            return Err(Erreur::Etat);
        }
        #[cfg(oem_novanet_ram)]
        if self.reseau_oem.is_none() {
            return Err(Erreur::Etat);
        }
        let etape = |i| super::registres::bases(self.profil, &self.carte, i);
        let mut lot = [etape(0)?.ok_or(Erreur::Etat)?; 10];
        for (i, e) in lot.iter_mut().enumerate().skip(1) {
            *e = etape(i)?.ok_or(Erreur::Etat)?;
        }
        if etape(lot.len())?.is_some() {
            return Err(Erreur::Etat);
        }
        // Une réponse absente peut suivre une consommation partielle.
        // Ne pas rouvrir le parcours par étapes après une telle incertitude.
        self.etat = Etat::Quarantaine;
        if !transmettre(&lot) {
            return Err(Erreur::Quarantaine);
        }
        self.configuration = lot.len();
        self.etat = Etat::Actif;
        Ok(())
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
        #[cfg(oem_novanet_ram)]
        if self.reseau_oem.is_none() {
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
    /// Enveloppe réseau du banc sans accès matériel. Une seule politique,
    /// figée avant la première proposition. Le décodeur NovaNet vérifie
    /// aussi les couples IP/port, les longueurs et les sommes de contrôle.
    #[cfg(net2_ram)]
    pub fn reseau_ram(
        &mut self,
        b: Binding,
        verifier: fn(&[u8], bool) -> bool,
    ) -> Result<(), Erreur> {
        if self.bail != b
            || b.boot != *b"NET2-ISOLATION01"
            || self.etat != Etat::Preparation
            || self.configuration != 0
            || self.reseau_ram.is_some()
            || !matches!(self.profil, Profil::I219Tgp | Profil::AlxB0)
            || self.station != [0x52, 0x54, 0, 0x12, 0x34, 0x56]
            || self.pair != [2, 0x4e, 0x56, 0, 0, 1]
        {
            return Err(Erreur::Liaison);
        }
        self.reseau_ram = Some(verifier);
        Ok(())
    }

    /// Le profil de débit du banc est distinct du format de ses anneaux.
    /// La remise du plan et la lecture de configuration doivent précéder
    /// les deux sens du premier échange, y compris le prêt RX.
    #[cfg(all(net2_ram, net4_ram, vitesses_ram))]
    pub fn lier_ram_auto(
        &mut self,
        b: Binding,
        config: &super::phy::Configuration,
        port: u16,
        support: u16,
        pair: u16,
        resolu: Lien,
        relu: Lien,
    ) -> Result<Lien, Erreur> {
        self.actif(b)?;
        if self.reseau_ram.is_none()
            || self.configuration != 10
            || self.automatique.is_some()
            || self.lien != Lien::Coupe
            || self.prod_tx != 0
            || self.prod_rx != 0
        {
            return Err(Erreur::Etat);
        }
        let Some(mode) = config.confirmer(port, support, pair, resolu, relu) else {
            return self.incertain();
        };
        #[cfg(renegociation_ram)]
        {
            self.generation_lien = 1;
            self.capacites_lien = [port, support];
        }
        self.automatique = Some(mode);
        self.lien = mode;
        Ok(mode)
    }

    /// Dernière configuration confirmée. Zéro avant le premier accord.
    #[cfg(renegociation_ram)]
    pub fn generation_ram(&self) -> u64 {
        self.generation_lien
    }

    #[cfg(renegociation_ram)]
    pub fn mode_ram(&self) -> Option<Lien> {
        if self.etat != Etat::Actif || self.generation_lien == 0 {
            return None;
        }
        self.accord_ram().ok()?;
        self.automatique
    }

    #[cfg(renegociation_ram)]
    fn suspendre_ram(&mut self, b: Binding) -> Result<u64, Erreur> {
        self.actif(b)?;
        if self.mode_ram().is_none() || self.en_vol_ram() != [0, 0] {
            return Err(Erreur::Etat);
        }
        let Some(suivante) = self.generation_lien.checked_add(1) else {
            return self.incertain();
        };
        // Fermer TX et RX avant le premier échange avec le courtier.
        // Aucune série ni aucun crédit ne repart à zéro.
        self.automatique = Some(Lien::Negociation);
        self.lien = Lien::Negociation;
        Ok(suivante)
    }

    /// Transition sur un lien toujours admis. Le courtier sérialise chaque
    /// opération avec la fermeture et revalide l'accord au dernier retour.
    /// Une offre ou une réponse incertaine ne rouvre jamais l'ancien mode.
    #[cfg(renegociation_ram)]
    pub fn renegocier_ram(
        &mut self,
        b: Binding,
        offrir: impl FnOnce(u64) -> Option<([u16; 3], Lien)>,
        configurer: impl FnOnce(u64, Lien) -> Option<Lien>,
        confirmer: impl FnOnce(u64, Lien) -> Option<(u64, Lien)>,
    ) -> Result<(), Erreur> {
        let suivante = self.suspendre_ram(b)?;
        let accord = (|| {
            let ([port, support, pair], resolu) = offrir(suivante)?;
            (self.capacites_lien == [port, support]).then_some(())?;
            let plan = super::phy::preparer(port, support, pair, resolu)?;
            let relu = configurer(suivante, plan.lien())?;
            let mode = plan.confirmer(port, support, pair, resolu, relu)?;
            let (generation, retour) = confirmer(suivante, mode)?;
            (generation == suivante && retour == mode).then_some(mode)
        })();
        let Some(mode) = accord else {
            return self.incertain();
        };
        self.generation_lien = suivante;
        self.automatique = Some(mode);
        self.lien = mode;
        Ok(())
    }

    #[cfg(all(net2_ram, net4_ram, vitesses_ram))]
    fn accord_ram(&self) -> Result<(), Erreur> {
        // Le même ELF exécute aussi le protocole BAIL de Cycle::amorcer_ram.
        // Seule la liaison NET2 peut porter le filtre et la négociation NET4.
        // L'absence du filtre sur une telle liaison doit toujours bloquer.
        if self.bail.boot == *b"LAB-PRIVE-RAM-01"
            && self.ethertype == 0x88b5
            && self.reseau_ram.is_none()
            && self.automatique.is_none()
            && self.lien == (Lien::Actif { mbits: 1_000, duplex: true })
        {
            return Ok(());
        }
        if self.reseau_ram.is_none()
            || !matches!(self.automatique, Some(Lien::Actif { .. }))
            || self.automatique != Some(self.lien)
        {
            return Err(Erreur::Etat);
        }
        Ok(())
    }

    /// Compteurs des prêts encore imputés, y compris en quarantaine.
    #[cfg(any(net2_ram, oem_novanet_ram))]
    pub fn en_vol_ram(&self) -> [u64; 2] {
        [self.prod_tx - self.cons_tx, self.prod_rx - self.cons_rx]
    }

    #[cfg(oem_novanet_ram)]
    fn filtre(&self, trame: &[u8], tx: bool) -> bool {
        trame_oem(trame, tx) && self.reseau_oem.is_some_and(|verifier| verifier(trame, tx))
    }

    #[cfg(not(oem_novanet_ram))]
    fn filtre(&self, trame: &[u8], tx: bool) -> bool {
        let (src, dst) = if tx {
            (self.station, self.pair)
        } else {
            (self.pair, self.station)
        };
        #[cfg(net2_ram)]
        if let Some(verifier) = self.reseau_ram {
            return (60..=FRAME).contains(&trame.len())
                && trame[6..12] == src
                && (trame[..6] == dst
                    || tx
                        && matches!(
                            (&trame[..6], &trame[12..14]),
                            ([255, 255, 255, 255, 255, 255], [8, 0 | 6])
                                | ([51, 51, 255, 0, 0, 2] | [51, 51, 0, 1, 0, 2], [134, 221])
                        ))
                && verifier(trame, tx);
        }
        (14..=FRAME).contains(&trame.len())
            && trame[..6] == dst
            && trame[6..12] == src
            && trame[12..14] == self.ethertype.to_be_bytes()
    }

    /// Le port vient de terminer sa programmation. Aucun prêt ni engagement
    /// antérieur ne peut réutiliser cette observation initiale.
    pub fn sonder_initial(
        &mut self,
        bail: Binding,
        id: u32,
        lecture: &super::phy::Instantane,
    ) -> Result<Lien, Erreur> {
        self.actif(bail)?;
        if self.prod_tx != 0 || self.prod_rx != 0 || self.lien != Lien::Coupe {
            return Err(Erreur::Etat);
        }
        self.accepter_sondage(lecture.interpreter(self.profil, id))
    }

    fn accepter_sondage(&mut self, resultat: Option<Lien>) -> Result<Lien, Erreur> {
        self.lien = Lien::Coupe;
        #[cfg(all(net2_ram, net4_ram, vitesses_ram))]
        if self.reseau_ram.is_some() {
            return self.incertain();
        }
        let Some(lien) = resultat else {
            return self.incertain();
        };
        self.lien = lien;
        Ok(lien)
    }

    pub fn lien(&mut self, bail: Binding, bmsr: [u16; 2], resolu: u32) -> Result<Lien, Erreur> {
        self.actif(bail)?;
        self.lien = Lien::Coupe;
        #[cfg(any(oem_auto_ram, all(net2_ram, net4_ram, vitesses_ram)))]
        if self.lien_sous_controle() {
            // Le chemin historique peut signaler une perte, jamais ouvrir
            // ni rétablir un port dont le courtier négocie le mode.
            self.automatique = Some(Lien::Coupe);
            return match silicium::lien(self.profil, bmsr, resolu) {
                Ok(Lien::Coupe) => Ok(Lien::Coupe),
                _ => self.incertain(),
            };
        }
        self.lien = match silicium::lien(self.profil, bmsr, resolu) {
            // Les prêts restent en compte. Un nouvel échantillon favorable
            // ne peut pas rouvrir ce bail après une faute distante.
            Err(Erreur::Quarantaine) => return self.incertain(),
            autre => autre?,
        };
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
        #[cfg(any(oem_auto_ram, all(net2_ram, net4_ram, vitesses_ram)))]
        self.accord_ram()?;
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
        #[cfg(oem_novanet_ram)]
        if occupes != 0 {
            return Err(Erreur::Plein);
        }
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
    /// Rang absolu du prochain prêt RX possible, indépendamment de TX.
    /// La consultation ne réserve rien et ne constate aucune arrivée.
    /// Un prêt en cours produit Ok(None) tant que le bail reste actif.
    #[cfg(oem_autonome_ram)]
    pub fn disponible_rx_oem(&self, bail: Binding) -> Result<Option<u64>, Erreur> {
        match self.prochain_rx(bail) {
            Ok(rang) => Ok(Some(rang)),
            Err(Erreur::Plein) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn prochain_rx(&self, bail: Binding) -> Result<u64, Erreur> {
        self.actif(bail)?;
        #[cfg(any(oem_auto_ram, all(net2_ram, net4_ram, vitesses_ram)))]
        self.accord_ram()?;
        let serie = self.prod_rx.checked_add(1).ok_or(Erreur::Etat)?;
        #[cfg(oem_novanet_ram)]
        if self.prod_rx != self.cons_rx {
            return Err(Erreur::Plein);
        }
        if self.prod_rx - self.cons_rx == u64::from(u8::MAX) {
            return Err(Erreur::Plein);
        }
        Ok(serie)
    }

    pub fn preter_rx(&mut self, bail: Binding) -> Result<Descripteur, Erreur> {
        let serie = self.prochain_rx(bail)?;
        let index = self.prod_rx as u8;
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
        // Le dialogue privé exige une fin attribuable et une copie de la
        // taille exacte hors FCS. Sur discordance, le prêt reste compté.
        #[cfg(oem_novanet_ram)]
        if rx != Rx::Trame(copie.len()) || !self.filtre(copie, false) {
            return self.incertain();
        }
        self.cons_rx += 1;
        #[cfg(not(oem_novanet_ram))]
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

/// Parcours privé commun TGP/ALX. Les observations sont fournies par le
/// courtier sous exclusion. Aucune de ces valeurs ne vaut titre de plateforme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EtatFile {
    pub phase: Etat,
    pub lien: Lien,
    pub tx: [u64; 2],
    pub rx: [u64; 2],
    pub derniere_irq: u64,
    pub en_attente: Option<Irq>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Acquit {
    LectureIcr,
    /// Valeur W1C effectivement acquittée. Pour un événement de lien,
    /// la source PHY doit également avoir été traitée.
    Alx {
        mac: Option<u32>,
        phy: bool,
    },
}
pub enum Completion<'a> {
    Intel {
        index: u8,
        serie: u64,
        dd: &'a [u8; 16],
    },
    Alx {
        consommateur: u16,
        serie: u64,
    },
}
pub struct Cycle {
    port: Port,
    numero: u64,
    attente: Option<Irq>,
    echeance: Option<(u64, u64)>,
}
impl Cycle {
    /// Après programmation des bases. Aucune reprise d'une file en vol.
    pub fn prendre(port: Port, b: Binding) -> Result<Self, Erreur> {
        port.actif(b)?;
        if !matches!(port.profil, Profil::I219Tgp | Profil::AlxB0)
            || port.prod_tx != 0
            || port.prod_rx != 0
        {
            return Err(Erreur::Etat);
        }
        Ok(Self {
            port,
            numero: 0,
            attente: None,
            echeance: None,
        })
    }
    pub fn etat(&self) -> EtatFile {
        let p = &self.port;
        EtatFile {
            phase: p.etat,
            lien: p.lien,
            tx: [p.cons_tx, p.prod_tx],
            rx: [p.cons_rx, p.prod_rx],
            derniere_irq: self.numero,
            en_attente: self.attente,
        }
    }
    fn pret(&self, b: Binding) -> Result<(), Erreur> {
        self.port.actif(b)?;
        (self.attente.is_none() && self.echeance.is_none())
            .then_some(())
            .ok_or(Erreur::Etat)
    }
    /// Le délai est imposé par le profil appelant, en unités de son horloge
    /// monotone. Aucun passage implicite en sondage en l'absence de livraison.
    pub fn attendre_alx(&mut self, b: Binding, maintenant: u64, limite: u64) -> Result<(), Erreur> {
        self.pret(b)?;
        if self.port.profil != Profil::AlxB0 || limite <= maintenant {
            return self.port.incertain();
        }
        self.echeance = Some((maintenant, limite));
        Ok(())
    }
    pub fn reception_alx(
        &mut self,
        b: Binding,
        maintenant: u64,
        livraison: Option<(u64, u32)>,
    ) -> Result<Option<Irq>, Erreur> {
        self.port.actif(b)?;
        let Some((avant, limite)) = self.echeance else {
            return self.port.incertain();
        };
        if maintenant < avant || maintenant >= limite {
            return self.port.incertain();
        }
        let Some((n, cause)) = livraison else {
            self.echeance = Some((maintenant, limite));
            return Ok(None);
        };
        if cause == 0 {
            return self.port.incertain();
        }
        self.echeance = None;
        self.signaler(b, n, cause).map(Some)
    }
    pub fn sonder(
        &mut self,
        b: Binding,
        id: u32,
        c: &mut impl super::phy::Canal,
    ) -> Result<Lien, Erreur> {
        self.pret(b)?;
        let Some((statut, resolu)) = super::phy::liaison(self.port.profil, c, id) else {
            return self.port.incertain();
        };
        match self.port.lien(b, statut, resolu) {
            Ok(l) => Ok(l),
            Err(_) => self.port.incertain(),
        }
    }
    /// Exiger la concordance des annonces et de la résolution avant le MAC.
    pub fn sonder_negocie(
        &mut self,
        b: Binding,
        id: u32,
        c: &mut impl super::phy::Canal,
    ) -> Result<Lien, Erreur> {
        self.pret(b)?;
        self.port.lien = Lien::Coupe;
        let resultat = super::phy::negocie(self.port.profil, c, id);
        self.port.accepter_sondage(resultat)
    }
    pub fn acquitter_lien_alx(
        &mut self,
        b: Binding,
        n: u64,
        mac: u32,
        id: u32,
        c: &mut impl super::phy::Canal,
    ) -> Result<(), Erreur> {
        self.port.actif(b)?;
        if self.port.profil != Profil::AlxB0
            || self.numero != n
            || !self
                .attente
                .is_some_and(|i| i.lien && i.acquitter == Some(mac))
            || super::phy::cause_lien_alx(c, id).is_none()
        {
            return self.port.incertain();
        }
        self.attente = None;
        Ok(())
    }
    /// Numéro monotone de livraison par le courtier dans ce bail. Une IRQ
    /// ne donne ni crédit TX ni preuve de réception. Ne jamais écraser une
    /// cause encore ouverte par une seconde lecture potentiellement destructive.
    pub fn signaler(&mut self, b: Binding, n: u64, cause: u32) -> Result<Irq, Erreur> {
        self.port.actif(b)?;
        if self.echeance.is_some()
            || self.attente.is_some()
            || self.numero.checked_add(1) != Some(n)
        {
            return self.port.incertain();
        }
        let irq = self.port.irq(b, cause)?;
        self.numero = n;
        self.attente = Some(irq);
        Ok(irq)
    }
    pub fn acquitter(&mut self, b: Binding, n: u64, fait: Acquit) -> Result<(), Erreur> {
        self.port.actif(b)?;
        let Some(irq) = self.attente else {
            return self.port.incertain();
        };
        // Une affirmation du client ne solde plus une cause PHY. Utiliser
        // acquitter_lien_alx sous la garde du courtier.
        if self.port.profil == Profil::AlxB0 && irq.lien {
            return self.port.incertain();
        }
        let attendu = if self.port.profil == Profil::AlxB0 {
            Acquit::Alx {
                mac: irq.acquitter,
                phy: irq.lien,
            }
        } else {
            Acquit::LectureIcr
        };
        if n != self.numero || fait != attendu {
            return self.port.incertain();
        }
        self.attente = None;
        Ok(())
    }
    pub fn lien(&mut self, b: Binding, bmsr: [u16; 2], resolu: u32) -> Result<Lien, Erreur> {
        self.pret(b)?;
        self.port.lien(b, bmsr, resolu)
    }
    pub fn emettre(
        &mut self,
        b: Binding,
        coupon: u8,
        trame: &[u8],
        tampon: &mut [u8],
    ) -> Result<Descripteur, Erreur> {
        self.pret(b)?;
        self.port.emettre(b, coupon, trame, tampon)
    }
    pub fn completer(&mut self, b: Binding, c: Completion<'_>) -> Result<u8, Erreur> {
        self.pret(b)?;
        match (self.port.profil, c) {
            (Profil::I219Tgp, Completion::Intel { index, serie, dd }) => {
                self.port.dd_intel(b, index, serie, dd)
            }
            (
                Profil::AlxB0,
                Completion::Alx {
                    consommateur,
                    serie,
                },
            ) => self.port.cons_alx(b, consommateur, serie),
            _ => self.port.incertain(),
        }
    }
    pub fn preter_rx(&mut self, b: Binding) -> Result<Descripteur, Erreur> {
        self.pret(b)?;
        self.port.preter_rx(b)
    }
    pub fn recevoir(
        &mut self,
        b: Binding,
        index: u8,
        serie: u64,
        desc: &[u8; 16],
        copie: &[u8],
    ) -> Result<Rx, Erreur> {
        self.pret(b)?;
        self.port.recevoir(b, index, serie, desc, copie)
    }
    /// Transfert du solde au courtier. La restitution exige encore ses
    /// preuves privilégiées (drainage, invalidations, prêts, garde continue).
    pub fn sceller(self, b: Binding) -> Option<[u64; 2]> {
        self.pret(b).ok()?;
        self.port.sceller_rx(b)
    }
}

/// Fil privé du courtier RAM. Les champs variables de réception restent
/// contrôlés par les décodeurs de complétion, de prêt, d'IRQ et de délai.
pub mod remise_ram {
    use super::super::registres;
    use super::{Binding, Cycle, Lien, Profil};

    /// Le transport privilégié renvoie les 128 octets en place. Vérifier
    /// les parties immuables avant d'utiliser une sortie ou un crédit.
    pub fn retour(demande: &[u8; 128], reponse: &[u8; 128], taille: u64) -> bool {
        if taille != 128
            || demande[1..8] != [0; 7]
            || demande[8..16] == [0; 8]
            || demande[..16] != reponse[..16]
        {
            return false;
        }
        match demande[0] {
            1 => reponse[16..].iter().all(|&x| x == 0),
            2 => true, // Charge utile vérifiée selon la forme attendue par le cycle.
            4 => demande[16..24] == reponse[16..24] && reponse[32..].iter().all(|&x| x == 0),
            6 => demande[16..24] == reponse[16..24] && reponse[28..].iter().all(|&x| x == 0),
            3 | 5 | 7..=9 => demande == reponse,
            _ => false,
        }
    }

    /// Écho privé à un seul TX en vol. Contrôler le retour complet avant
    /// de reconnaître une IRQ ou de solder un crédit. Hors de ce banc une
    /// réception quelconque ne doit évidemment pas être un écho du TX.
    pub fn echo_avant_irq(
        profil: Profil,
        generation: u64,
        serie: u64,
        tx: &[u8; 16],
        trame: &[u8; 60],
        w: &[u8; 128],
    ) -> bool {
        // Le pair privé inverse les deux stations, conserve la génération
        // et transforme la fin du défi, numéro de série compris.
        if trame[..14] != [2, 0, 0, 0, 0, 2, 2, 0, 0, 0, 0, 1, 0x88, 0xb5]
            || trame[14..22] != generation.to_le_bytes()
            || trame[22..30] != serie.to_le_bytes()
        {
            return false;
        }
        let mut attendu = *trame;
        attendu[..6].copy_from_slice(&trame[6..12]);
        attendu[6..12].copy_from_slice(&trame[..6]);
        for x in &mut attendu[22..] {
            *x ^= 0xa5;
        }
        if generation == 0
            || serie == 0
            || w[..8] != [2, 0, 0, 0, 0, 0, 0, 0]
            || w[8..16] != generation.to_le_bytes()
            || w[48..108] != attendu[..]
            || w[112..120] != serie.to_le_bytes()
            || w[120..] != [0; 8]
        {
            return false;
        }
        let mut rx = [0; 16];
        let mut fin = [0; 16];
        let cause: u32 = match profil {
            Profil::I219Tgp => {
                fin = *tx;
                fin[12] = 1;
                rx[8] = 3;
                rx[12] = 60;
                0x81
            }
            Profil::AlxB0 => {
                fin[0] = (serie % 256) as u8;
                let index = ((serie - 1) % 256) as u16;
                rx[2..4].copy_from_slice(&((index << 4) | 1).to_le_bytes());
                rx[12] = 64;
                rx[15] = 128;
                0x18000
            }
            _ => return false,
        };
        w[16..32] == fin && w[32..48] == rx && w[108..112] == cause.to_le_bytes()
    }

    /// Quatre champs au plus dans le contrat privé actuel (ALX en utilise quatre).
    pub fn commande(p: Profil, g: u64, lien: Option<Lien>) -> Option<[u8; 128]> {
        if !matches!(p, Profil::I219Tgp | Profil::AlxB0) || g == 0 {
            return None;
        }
        let mut w = [0; 128];
        w[0] = if lien.is_some() { 7 } else { 8 };
        w[8..16].copy_from_slice(&g.to_le_bytes());
        for i in 0..=4 {
            let champ = match lien {
                Some(l) => registres::moteurs(p, l, i).ok()?,
                None => registres::arret(p, i),
            };
            let Some(c) = champ else {
                return (i != 0).then_some(w);
            };
            if i == 4 {
                return None;
            }
            let a = 16 + 12 * i;
            w[a..a + 2].copy_from_slice(&c.offset.to_le_bytes());
            w[a + 4..a + 8].copy_from_slice(&c.masque.to_le_bytes());
            w[a + 8..a + 12].copy_from_slice(&c.bits.to_le_bytes());
        }
        None
    }

    impl Cycle {
        /// Publication d'un prêt RAM. Consommer le cycle sur toute ambiguïté,
        /// y compris une réponse perdue après publication. Le courtier conserve
        /// ses comptes de prêts et sa décision de quarantaine.
        pub fn offrir_ram<E>(
            mut self,
            b: Binding,
            transport: impl FnOnce([u8; 128]) -> Result<([u8; 128], u64), E>,
        ) -> Result<Option<Self>, E> {
            if b.epoch != b.incarnation || b.epoch == 0 || self.pret(b).is_err() {
                return Ok(None);
            }
            let Ok(d) = self.preter_rx(b) else {
                return Ok(None);
            };
            let mut w = [0; 128];
            w[0] = 9;
            w[8..16].copy_from_slice(&b.incarnation.to_le_bytes());
            w[16..24].copy_from_slice(&d.serie.to_le_bytes());
            w[24..40].copy_from_slice(&d.octets);
            let e = registres::producteur(self.port.profil, false, d.index);
            w[40..42].copy_from_slice(&e.offset.to_le_bytes());
            w[42] = e.bits;
            w[44..48].copy_from_slice(&e.valeur.to_le_bytes());
            let (r, n) = transport(w)?;
            Ok(retour(&w, &r, n).then_some(self))
        }

        /// Profil isolé existant. L'accord PHY/MAC et les deux premiers
        /// prêts acquittés précèdent l'ordre de marche. Le premier RDT Intel
        /// à zéro ne suffit pas. Aucun nouvel essai après un retour incertain.
        pub fn amorcer_ram<E>(
            mut self,
            b: Binding,
            identite: u32,
            canal: &mut impl super::super::phy::Canal,
            mut transport: impl FnMut([u8; 128]) -> Result<([u8; 128], u64), E>,
        ) -> Result<Option<Self>, E> {
            if b.epoch == 0
                || b.epoch != b.incarnation
                || self.numero != 0
                || self.port.prod_rx != 0
                || self.port.prod_tx != 0
                || self.pret(b).is_err()
            {
                return Ok(None);
            }
            let Ok(lien) = self.sonder_negocie(b, identite, canal) else {
                return Ok(None);
            };
            if lien
                != (Lien::Actif {
                    mbits: 1000,
                    duplex: true,
                })
            {
                return Ok(None);
            }
            let Some(w) = commande(self.port.profil, b.incarnation, Some(lien)) else {
                return Ok(None);
            };
            for _ in 0..2 {
                let Some(c) = self.offrir_ram(b, &mut transport)? else {
                    return Ok(None);
                };
                self = c;
            }
            let (r, n) = transport(w)?;
            Ok(retour(&w, &r, n).then_some(self))
        }

        /// Profil strict de l'acteur isolé seulement. Deux prêts initiaux,
        /// puis un prêt avant chaque série suivante. Une livraison IRQ par
        /// série dans ce protocole RAM. Ces comptes absolus ne rebouclent pas
        /// avec les indices matériels. Garder la demande d'arrêt du bon bail
        /// même si le rapprochement interdit de proposer le moindre solde.
        pub fn arreter_series_ram<E>(
            self,
            b: Binding,
            series: u64,
            transport: impl FnOnce([u8; 128]) -> Result<([u8; 128], u64), E>,
        ) -> Result<Option<[u64; 2]>, E> {
            let avant = self.etat();
            let solde = self.arreter_et_sceller_ram(b, transport)?;
            Ok(solde.filter(|rx| {
                series != 0
                    && avant.tx == [series, series]
                    && avant.derniere_irq == series
                    && avant.rx == *rx
                    && rx[0] == series
                    && series.checked_add(1) == Some(rx[1])
            }))
        }

        /// Consommer le cycle même si le retour manque. Dans ce profil RAM
        /// époque et incarnation portent la même génération. Seul un arrêt
        /// corrélé permet de proposer les soldes au courtier. Celui-ci garde
        /// ses propres comptes et la décision de restitution. Un écho correct
        /// ne démontre ni repos matériel ni extinction des écritures postées.
        pub fn arreter_et_sceller_ram<E>(
            self,
            b: Binding,
            transport: impl FnOnce([u8; 128]) -> Result<([u8; 128], u64), E>,
        ) -> Result<Option<[u64; 2]>, E> {
            if b != self.port.bail || b.epoch != b.incarnation {
                return Ok(None);
            }
            let Some(ordre) = commande(self.port.profil, b.incarnation, None) else {
                return Ok(None);
            };
            let (reponse, taille) = transport(ordre)?;
            if !retour(&ordre, &reponse, taille) {
                return Ok(None);
            }
            Ok(self.sceller(b))
        }
    }
}

#[cfg(all(test, net2_ram, net4_ram))]
mod tests_ram {
    use super::*;
    use super::super::domaine::{Region, Sens::*};

    const TITRE: Binding = Binding {
        boot: *b"NET2-ISOLATION01",
        port: 1,
        owner: 32,
        incarnation: 1,
        channel: 7,
        epoch: 1,
    };
    const A: [u8; 6] = [0x52, 0x54, 0, 0x12, 0x34, 0x56];
    const B: [u8; 6] = [2, 0x4e, 0x56, 0, 0, 1];

    fn ouvrir(p: Profil, filtre: bool) -> Port {
        let alx = p == Profil::AlxB0;
        let sens = if alx { Lire } else { DescripteurMixte };
        let region = |base, pages, sens| Region { base, pages, sens };
        let carte = Carte {
            tx: region(4096, 1, sens),
            rx: region(8192, 1, sens),
            retours: alx.then_some(region(12288, 1, Ecrire)),
            donnees_tx: region(0x100000, 128, Lire),
            donnees_rx: region(0x200000, 128, Ecrire),
        };
        let mut port = Port::ouvrir(p, TITRE, carte, A, B, 0x0800).unwrap();
        if filtre {
            port.reseau_ram(TITRE, |f, tx| tx && f[12..14] == [8, 0]).unwrap();
        }
        port
    }

    fn offres(port: &mut Port, admis: bool) {
        let mut f = [0; 60];
        f[..6].copy_from_slice(&B);
        f[6..12].copy_from_slice(&A);
        f[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
        let mut tampon = [0xa5; 60];
        let coupon = u8::from(port.prod_tx != 0);
        assert_eq!(port.emettre(TITRE, coupon, &f, &mut tampon).is_ok(), admis);
        assert_eq!(tampon, if admis { f } else { [0xa5; 60] });
        assert_eq!(port.preter_rx(TITRE).is_ok(), admis);
    }

    #[cfg(not(vitesses_ram))]
    #[test]
    fn temoin_net4_fixe() {
        for (p, statut) in [(Profil::I219Tgp, 0x83), (Profil::AlxB0, 0xa800)] {
            let mut port = ouvrir(p, true);
            port.soumettre_anneaux(TITRE, |_| true).unwrap();
            assert_eq!(
                port.lien(TITRE, [0x24; 2], statut),
                Ok(Lien::Actif { mbits: 1_000, duplex: true })
            );
            offres(&mut port, true);
            assert_eq!(port.en_vol_ram(), [1, 1]);
        }
    }

    #[cfg(vitesses_ram)]
    #[test]
    fn plan_puis_confirmation_unique_puis_coupure_sans_oubli_des_prets() {
        for p in [Profil::I219Tgp, Profil::AlxB0] {
            for (pair, mbits) in [
                (1, 10), (3, 100), (7, 1_000), (15, 2_500), (31, 5_000),
                (63, 10_000), (127, 100_000),
            ] {
                let mode = Lien::Actif { mbits, duplex: true };
                let plan = super::super::phy::preparer(127, 127, pair, mode).unwrap();
                let lier = |port: &mut Port, b| {
                    port.lier_ram_auto(b, &plan, 127, 127, pair, mode, mode)
                };
                let mut port = ouvrir(p, true);
                assert_eq!(lier(&mut port, TITRE), Err(Erreur::Etat));
                port.soumettre_anneaux(TITRE, |_| true).unwrap();
                for autre in [
                    Binding { incarnation: 2, ..TITRE },
                    Binding { epoch: 2, ..TITRE },
                    Binding { owner: 33, ..TITRE },
                ] {
                    assert_eq!(lier(&mut port, autre), Err(Erreur::Liaison));
                }
                offres(&mut port, false);
                assert_eq!(port.en_vol_ram(), [0, 0]);
                assert_eq!(lier(&mut port, TITRE), Ok(mode));
                assert_eq!(lier(&mut port, TITRE), Err(Erreur::Etat));
                offres(&mut port, true);
                assert_eq!(port.lien(TITRE, [0, 0], 0), Ok(Lien::Coupe));
                assert_eq!(lier(&mut port, TITRE), Err(Erreur::Etat));
                offres(&mut port, false);
                assert_eq!(port.en_vol_ram(), [1, 1]);
                assert_eq!(port.retirer(TITRE), Ok(Etat::Quarantaine));
            }
        }
    }

    #[cfg(vitesses_ram)]
    #[test]
    fn le_temoin_bail_et_la_liaison_net4_sont_distincts() {
        let b = Binding { boot: *b"LAB-PRIVE-RAM-01", ..TITRE };
        for (profil, statut) in [(Profil::I219Tgp, 0x83), (Profil::AlxB0, 0xa800)] {
            let brut = ouvrir(profil, false);
            let mut temoin = Port::ouvrir(profil, b, brut.carte, A, B, 0x88b5).unwrap();
            assert!(temoin.reseau_ram(b, |_, _| true).is_err());
            temoin.soumettre_anneaux(b, |_| true).unwrap();
            temoin.lien(b, [0x24; 2], statut).unwrap();
            let mut f = [0; 60];
            f[..6].copy_from_slice(&B);
            f[6..12].copy_from_slice(&A);
            f[12..14].copy_from_slice(&0x88b5u16.to_be_bytes());
            assert!(temoin.preter_rx(b).is_ok());
            assert!(temoin.emettre(b, 0, &f, &mut [0; 60]).is_ok());
            assert_eq!(temoin.en_vol_ram(), [1, 1]);

            // Même trame et même lien local, mais sans le filtre du lot NET4.
            let mut nu = Port::ouvrir(profil, TITRE, ouvrir(profil, false).carte, A, B, 0x88b5).unwrap();
            nu.soumettre_anneaux(TITRE, |_| true).unwrap();
            nu.lien(TITRE, [0x24; 2], statut).unwrap();
            assert_eq!(nu.preter_rx(TITRE), Err(Erreur::Etat));
            assert_eq!(nu.emettre(TITRE, 0, &f, &mut [0; 60]), Err(Erreur::Etat));
            assert_eq!(nu.en_vol_ram(), [0, 0]);
        }
    }

    #[cfg(vitesses_ram)]
    #[test]
    fn aucun_pret_sans_filtre_sans_plan_ou_apres_rupture() {
        let mode = Lien::Actif { mbits: 100, duplex: true };
        let plan = super::super::phy::preparer(7, 7, 3, mode).unwrap();
        let lier = |port: &mut Port, relu| {
            port.lier_ram_auto(TITRE, &plan, 7, 7, 3, mode, relu)
        };
        for (p, statut) in [(Profil::I219Tgp, 0x43), (Profil::AlxB0, 0x6800)] {
            let mut brut = ouvrir(p, false);
            brut.soumettre_anneaux(TITRE, |_| true).unwrap();
            assert_eq!(lier(&mut brut, mode), Err(Erreur::Etat));
            offres(&mut brut, false);
            let mut rejet = ouvrir(p, true);
            assert!(rejet.soumettre_anneaux(TITRE, |_| false).is_err());
            assert!(lier(&mut rejet, mode).is_err());
            offres(&mut rejet, false);

            for cas in 0..3 {
                let mut port = ouvrir(p, true);
                port.soumettre_anneaux(TITRE, |_| true).unwrap();
                match cas {
                    0 => assert_eq!(lier(&mut port, Lien::Coupe), Err(Erreur::Quarantaine)),
                    1 => assert!(port.lien(TITRE, [0x24; 2], statut).is_err()),
                    _ => {
                        assert_eq!(lier(&mut port, mode), Ok(mode));
                        assert_eq!(port.lien(TITRE, [0, 0], 0), Ok(Lien::Coupe));
                    }
                }
                assert!(lier(&mut port, mode).is_err());
                offres(&mut port, false);
                assert_eq!(port.en_vol_ram(), [0, 0]);
            }
        }
    }

    #[cfg(renegociation_ram)]
    fn port_actif(profil: Profil) -> Port {
        let mut p = ouvrir(profil, false);
        p.reseau_ram(TITRE, |f, _| f[12..14] == [8, 0]).unwrap();
        let mode = Lien::Actif { mbits: 100_000, duplex: true };
        let plan = super::super::phy::preparer(127, 127, 127, mode).unwrap();
        assert_eq!((p.generation_ram(), p.mode_ram()), (0, None));
        p.soumettre_anneaux(TITRE, |_| true).unwrap();
        p.lier_ram_auto(TITRE, &plan, 127, 127, 127, mode, mode).unwrap();
        assert_eq!((p.generation_ram(), p.mode_ram()), (1, Some(mode)));
        p
    }

    #[cfg(renegociation_ram)]
    #[test]
    fn meme_port_memes_series_et_generations_distinctes_meme_a_vitesse_egale() {
        for profil in [Profil::I219Tgp, Profil::AlxB0] {
            let mut p = port_actif(profil);
            for (g, pair, mbits) in [(2, 15, 2_500), (3, 127, 100_000), (4, 65, 100_000)] {
                let mode = Lien::Actif { mbits, duplex: true };
                offres(&mut p, true);
                let rang = g - 1;
                // Un descripteur soldé dans chaque sens avant le changement.
                if profil == Profil::I219Tgp {
                    let i = (rang - 1) as u8;
                    let mut d = silicium::decrire_tx(profil, 0x100000 + (rang - 1) * 2048, 60);
                    d[12] = 1;
                    assert!(p.dd_intel(TITRE, i, rang, &d).unwrap() != 0);
                } else {
                    assert!(p.cons_alx(TITRE, rang as u16, rang).unwrap() != 0);
                }
                assert_eq!(p.suspendre_ram(TITRE), Err(Erreur::Etat));
                assert_eq!(p.en_vol_ram(), [0, 1]);
                let mut retour = [0; 16];
                if profil == Profil::I219Tgp {
                    retour[8] = 3;
                    retour[12] = 60;
                } else {
                    retour[2] = ((rang - 1) * 16 + 1) as u8;
                    retour[12] = 64;
                    retour[15] = 128;
                }
                let mut trame = [0; 60];
                trame[..6].copy_from_slice(&A);
                trame[6..12].copy_from_slice(&B);
                trame[12..14].copy_from_slice(&[8, 0]);
                assert_eq!(
                    p.recevoir(TITRE, (rang - 1) as u8, rang, &retour, &trame),
                    Ok(Rx::Trame(60))
                );
                p.renegocier_ram(
                    TITRE,
                    |numero| {
                        assert_eq!(numero, g);
                        Some(([127, 127, pair], mode))
                    },
                    |numero, choisi| {
                        assert_eq!((numero, choisi), (g, mode));
                        Some(mode)
                    },
                    |numero, relu| {
                        assert_eq!((numero, relu), (g, mode));
                        Some((g, mode))
                    },
                ).unwrap();
                assert_eq!((p.generation_ram(), p.mode_ram()), (g, Some(mode)));
                assert_eq!((p.prod_tx, p.prod_rx, p.cons_tx, p.cons_rx), (rang, rang, rang, rang));
                assert_eq!(p.bail, TITRE);
                assert!(p.soumettre_anneaux(TITRE, |_| panic!()).is_err());
            }
            assert_eq!(p.retirer(TITRE), Ok(Etat::Retire));
            assert_eq!(p.mode_ram(), None);
        }
    }

    #[cfg(renegociation_ram)]
    #[test]
    fn suspension_refusee_sur_dette_et_depots_fermes_pendant_transition() {
        for profil in [Profil::I219Tgp, Profil::AlxB0] {
            let mut p = port_actif(profil);
            let ancien = Binding { incarnation: 2, ..TITRE };
            assert_eq!(p.suspendre_ram(ancien), Err(Erreur::Liaison));
            offres(&mut p, true);
            assert_eq!(
                p.renegocier_ram(TITRE, |_| panic!(), |_, _| panic!(), |_, _| panic!()),
                Err(Erreur::Etat)
            );
            assert_eq!(p.en_vol_ram(), [1, 1]);
            assert_eq!(p.generation_ram(), 1);
            assert_eq!(p.retirer(TITRE), Ok(Etat::Quarantaine));

            let mut p = port_actif(profil);
            assert_eq!(p.suspendre_ram(TITRE), Ok(2));
            assert_eq!((p.mode_ram(), p.generation_ram()), (None, 1));
            assert_eq!(p.suspendre_ram(TITRE), Err(Erreur::Etat));
            offres(&mut p, false);
            assert_eq!(p.en_vol_ram(), [0, 0]);
        }
    }

    #[cfg(renegociation_ram)]
    #[test]
    fn echec_de_transition_sans_retour_au_mode_precedent() {
        let plein = Lien::Actif { mbits: 100_000, duplex: true };
        let reduit = Lien::Actif { mbits: 2_500, duplex: true };
        for cas in 0..=10 {
            let mut p = port_actif(Profil::AlxB0);
            let resultat = p.renegocier_ram(
                TITRE,
                |_| match cas {
                    0 => None,
                    1 => Some(([127, 127, 0], Lien::Coupe)),
                    2 => Some(([63, 127, 15], reduit)),
                    3 => Some(([127, 63, 15], reduit)),
                    4 => Some(([127, 127, 127], reduit)),
                    _ => Some(([127, 127, 15], reduit)),
                },
                |_, _| match cas {
                    5 => None,
                    6 => Some(plein),
                    7 => Some(Lien::Actif { mbits: 2_500, duplex: false }),
                    8..=10 => Some(reduit),
                    _ => panic!("configuration inattendue"),
                },
                |g, _| match cas {
                    8 => None,
                    9 => Some((g - 1, reduit)),
                    10 => Some((g, plein)),
                    _ => panic!("confirmation inattendue"),
                },
            );
            assert_eq!(resultat, Err(Erreur::Quarantaine));
            assert_eq!((p.mode_ram(), p.generation_ram()), (None, 1));
            assert_eq!(p.suspendre_ram(TITRE), Err(Erreur::Etat));
            offres(&mut p, false);
            assert_eq!(p.retirer(TITRE), Ok(Etat::Quarantaine));
        }
    }

    #[cfg(renegociation_ram)]
    #[test]
    fn coupure_ou_epuisement_interdit_la_transition() {
        let mut p = port_actif(Profil::I219Tgp);
        assert_eq!(p.lien(TITRE, [0; 2], 0), Ok(Lien::Coupe));
        assert_eq!(p.suspendre_ram(TITRE), Err(Erreur::Etat));
        offres(&mut p, false);

        let mut p = port_actif(Profil::AlxB0);
        p.generation_lien = u64::MAX;
        assert_eq!(p.suspendre_ram(TITRE), Err(Erreur::Quarantaine));
        assert_eq!((p.generation_ram(), p.mode_ram()), (u64::MAX, None));
        offres(&mut p, false);
    }
}

#[cfg(any(oem_auto_ram, test))]
impl Port {
    /// Proposition initiale du pilote OEM privé, sur les anneaux du bail.
    /// Le courtier garde son original, sa relecture MAC et l'armement.
    pub fn sonder_automatique(
        &mut self,
        bail: Binding,
        id: u32,
        lecture: &super::phy::Instantane,
    ) -> Result<Lien, Erreur> {
        self.actif(bail)?;
        if self.prod_tx != 0 || self.prod_rx != 0 || self.lien != Lien::Coupe {
            return Err(Erreur::Etat);
        }
        #[cfg(oem_auto_ram)]
        if self.automatique.is_some() {
            return Err(Erreur::Etat);
        }
        let lien = self.accepter_sondage(lecture.automatique(self.profil, id))?;
        #[cfg(oem_auto_ram)]
        {
            self.automatique = Some(lien);
        }
        Ok(lien)
    }

    #[cfg(oem_auto_ram)]
    fn accord_ram(&self) -> Result<(), Erreur> {
        // Un sondage générique ou un retour apparent du lien ne peut
        // donner un crédit ni créer un nouveau prêt sur ce bail.
        #[cfg(oem_novanet_ram)]
        if !self.confirme_oem {
            return Err(Erreur::Etat);
        }
        if self.automatique != Some(self.lien) || !matches!(self.lien, Lien::Actif { .. }) {
            return Err(Erreur::Etat);
        }
        Ok(())
    }
}

#[cfg(any(oem_auto_ram, all(net2_ram, net4_ram, vitesses_ram)))]
impl Port {
    fn lien_sous_controle(&self) -> bool {
        #[cfg(oem_auto_ram)]
        {
            true
        }
        #[cfg(not(oem_auto_ram))]
        {
            self.reseau_ram.is_some()
        }
    }
}

#[cfg(all(test, oem_auto_ram))]
mod tests_oem_auto {
    use super::super::{domaine::{Region, Sens::*}, phy::Instantane, registres::preparation_mac};
    use super::*;

    const BAIL: Binding = Binding {
        boot: *b"LAB-PRIVE-RAM-01",
        port: 71,
        owner: 91,
        incarnation: 7,
        channel: 4,
        epoch: 5,
    };
    const PROFILS: [(Profil, u32); 2] =
        [(Profil::I219Tgp, 0x1234_a5bc), (Profil::AlxB0, 0x3456_789b)];

    fn ouvrir(p: Profil) -> Port {
        let alx = p == Profil::AlxB0;
        let sens = if alx { Lire } else { DescripteurMixte };
        let region = |base, pages, sens| Region { base, pages, sens };
        let carte = Carte {
            tx: region(4096, 1, sens),
            rx: region(8192, 1, sens),
            retours: alx.then_some(region(12288, 1, Ecrire)),
            donnees_tx: region(0x100000, 128, Lire),
            donnees_rx: region(0x200000, 128, Ecrire),
        };
        #[cfg(not(oem_novanet_ram))]
        {
            Port::ouvrir(p, BAIL, carte, [2; 6], [4; 6], 0x0800).unwrap()
        }
        #[cfg(oem_novanet_ram)]
        {
            let mut port = Port::ouvrir(p, BAIL, carte, novanet::STATION, novanet::PAIR, 0x0800).unwrap();
            port.reseau_oem(BAIL, dialogue::autorise).unwrap();
            port
        }
    }

    #[cfg(oem_novanet_ram)]
    mod dialogue {
        use super::*;
        use novanet::{PAIR, STATION};

        const ANCIEN: Binding = Binding { incarnation: 6, ..BAIL };

        pub(super) fn arp(tx: bool) -> [u8; 60] {
            let mut f = [0; 60];
            let src = if tx { STATION } else { PAIR };
            f[..6].copy_from_slice(&if tx { [255; 6] } else { STATION });
            f[6..12].copy_from_slice(&src);
            f[12..21].copy_from_slice(&[8, 6, 0, 1, 8, 0, 6, 4, 0]);
            f[21] = if tx { 1 } else { 2 };
            f[22..28].copy_from_slice(&src);
            f[28..32].copy_from_slice(&[192, 0, 2, if tx { 1 } else { 2 }]);
            if !tx {
                f[32..38].copy_from_slice(&STATION);
            }
            f[38..42].copy_from_slice(&[192, 0, 2, if tx { 2 } else { 1 }]);
            f
        }

        fn pret(profil: Profil, id: u32) -> Port {
            let mut p = ouvrir(profil);
            p.soumettre_anneaux(BAIL, |_| true).unwrap();
            let lu = if profil == Profil::AlxB0 { 0xa800 } else { 0x83 };
            p.sonder_automatique(BAIL, id, &image(id, 0x4141, 0x3800, lu)).unwrap();
            p
        }

        #[test]
        fn politique_obligatoire_une_fois_sur_le_seul_bail_oem() {
            for (profil, _) in PROFILS {
                let carte = ouvrir(profil).carte;
                for (b, a, r, ty) in [
                    (Binding { boot: *b"NET2-ISOLATION01", ..BAIL }, STATION, PAIR, 0x0800),
                    (BAIL, [2; 6], PAIR, 0x0800),
                    (BAIL, STATION, [4; 6], 0x0800),
                    (BAIL, STATION, PAIR, 0x88b5),
                ] {
                    let mut p = Port::ouvrir(profil, b, carte, a, r, ty).unwrap();
                    assert_eq!(p.reseau_oem(b, trame_oem), Err(Erreur::Liaison));
                    assert_eq!(p.soumettre_anneaux(b, |_| panic!()), Err(Erreur::Etat));
                }
                let mut p = Port::ouvrir(profil, BAIL, carte, STATION, PAIR, 0x0800).unwrap();
                assert_eq!(p.reseau_oem(ANCIEN, trame_oem), Err(Erreur::Liaison));
                assert_eq!(p.configuration_anneaux(BAIL, 0), Err(Erreur::Etat));
                p.reseau_oem(BAIL, |_, _| false).unwrap();
                assert_eq!(p.reseau_oem(BAIL, trame_oem), Err(Erreur::Liaison));
                assert!(!p.filtre(&arp(true), true));
                p.soumettre_anneaux(BAIL, |_| true).unwrap();
                assert_eq!(p.reseau_oem(BAIL, trame_oem), Err(Erreur::Liaison));
            }
        }

        #[test]
        fn adresses_sens_groupes_tailles_et_bourrage() {
            for tx in [false, true] {
                let f = arp(tx);
                assert!(trame_oem(&f, tx));
                assert!(!trame_oem(&f, !tx));
                for i in [0, 6, 12, 21, 22, 28, 32, 38, 42, 59] {
                    let mut autre = f;
                    autre[i] ^= 1;
                    assert!(!trame_oem(&autre, tx));
                }
            }
            // Enveloppe DHCPv6. La somme et la transaction sont vérifiées
            // séparément par NovaNet dans l'acteur et le service.
            let mut f = [0; 66];
            f[..6].copy_from_slice(&[0x33, 0x33, 0, 1, 0, 2]);
            f[6..12].copy_from_slice(&STATION);
            f[12..22].copy_from_slice(&[0x86, 0xdd, 0x60, 0, 0, 0, 0, 12, 17, 64]);
            f[22..38].copy_from_slice(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 80, 84, 0, 255, 254, 18, 52, 86]);
            f[38..54].copy_from_slice(&[0xff, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 2]);
            f[54..60].copy_from_slice(&[2, 34, 2, 35, 0, 12]);
            f[62] = 1;
            assert!(trame_oem(&f, true));
            assert!(!trame_oem(&f, false));
            for i in [3, 5, 6, 14, 18, 19, 20, 22, 38, 53, 55, 57, 59, 62] {
                let mut autre = f;
                autre[i] ^= 0x10;
                assert!(!trame_oem(&autre, true), "{i}");
            }
            for n in 0..f.len() {
                assert!(!trame_oem(&f[..n], true));
            }
            assert!(!trame_oem(&[0; FRAME + 1], false));
        }

        #[test]
        fn longueur_udp_et_couples_de_ports_sans_extension_implicite() {
            // Le prédicat du courtier examine l'enveloppe, le décodeur
            // NovaNet applique ses propres contrôles de somme en plus.
            let mut f = [0; FRAME];
            f[..6].copy_from_slice(&PAIR);
            f[6..12].copy_from_slice(&STATION);
            f[12..15].copy_from_slice(&[8, 0, 0x45]);
            f[22..24].copy_from_slice(&[64, 17]);
            f[26..34].copy_from_slice(&[192, 0, 2, 1, 192, 0, 2, 2]);
            f[34..36].copy_from_slice(&42001u16.to_be_bytes());
            f[36..38].copy_from_slice(&43000u16.to_be_bytes());
            for n in [28u16, 29, 46, 47, 1500] {
                f[16..18].copy_from_slice(&n.to_be_bytes());
                f[38..40].copy_from_slice(&(n - 20).to_be_bytes());
                let trame = &f[..(14 + usize::from(n)).max(60)];
                assert!(trame_oem(trame, true));
                for i in [0, 5, 6, 14, 16, 20, 21, 23, 26, 30, 35, 37, 39] {
                    let mut autre = f;
                    autre[i] ^= 1;
                    assert!(!trame_oem(&autre[..trame.len()], true), "{n} {i}");
                }
            }
            f[16..18].copy_from_slice(&u16::MAX.to_be_bytes());
            assert!(!trame_oem(&f, true));
            f[16..18].copy_from_slice(&40u16.to_be_bytes());
            f[23] = 6;
            f[34..36].copy_from_slice(&42101u16.to_be_bytes());
            f[36..38].copy_from_slice(&43100u16.to_be_bytes());
            f[46] = 0x50;
            f[47] = 0x02;
            assert!(trame_oem(&f[..60], true));
            f[47] = 0x12;
            assert!(!trame_oem(&f[..60], true));
            f[47] = 0x10;
            f[59] = 1;
            assert!(!trame_oem(&f[..60], true));
        }

        pub(super) fn autorise(f: &[u8], tx: bool) -> bool {
            #[cfg(oem_autonome_ram)]
            if !tx && autonome::attendu(f) {
                return true;
            }
            f == arp(tx)
        }

        #[cfg(oem_autonome_ram)]
        mod autonome {
            use super::*;

            // Réponses IPv4/UDP du pair, sans FCS. Sommes IP et UDP calculées
            // sur les en-têtes ci-dessous et une charge uniforme de 0x5a.
            const CAS: [(u16, u16, u16); 4] = [
                (95, 0xb698, 0xa838),
                (96, 0xb697, 0xa7dc),
                (97, 0xb696, 0x4dda),
                (1514, 0xb10d, 0x608c),
            ];

            fn udp((n, ip, somme): (u16, u16, u16)) -> [u8; FRAME] {
                let mut f = [0; FRAME];
                f[..6].copy_from_slice(&STATION);
                f[6..12].copy_from_slice(&PAIR);
                f[12..15].copy_from_slice(&[8, 0, 0x45]);
                f[16..18].copy_from_slice(&(n - 14).to_be_bytes());
                f[20..24].copy_from_slice(&[0x40, 0, 64, 17]);
                f[24..26].copy_from_slice(&ip.to_be_bytes());
                f[26..34].copy_from_slice(&[192, 0, 2, 2, 192, 0, 2, 1]);
                f[34..36].copy_from_slice(&43000u16.to_be_bytes());
                f[36..38].copy_from_slice(&42001u16.to_be_bytes());
                f[38..40].copy_from_slice(&(n - 34).to_be_bytes());
                f[40..42].copy_from_slice(&somme.to_be_bytes());
                f[42..usize::from(n)].fill(0x5a);
                f
            }

            pub(super) fn attendu(f: &[u8]) -> bool {
                CAS.iter().any(|&cas| f.len() == usize::from(cas.0) && f == &udp(cas)[..f.len()])
            }

            fn fin(profil: Profil, index: u8, n: u16) -> [u8; 16] {
                let mut d = retour(profil, n);
                if profil == Profil::AlxB0 {
                    d[..4].copy_from_slice(&((16 * u32::from(index) + 1) << 16).to_le_bytes());
                    d[12..14].copy_from_slice(&(n + 4).to_le_bytes());
                }
                d
            }

            #[test]
            fn deux_tours_rx_avant_la_premiere_recolte_tx() {
                for (profil, id) in PROFILS {
                    let mut p = pret(profil, id);
                    assert_eq!(p.disponible_rx_oem(BAIL), Err(Erreur::Etat));
                    p.confirmer_oem(BAIL, p.lien).unwrap();
                    let mut tx = None;
                    for rang in 1..=513u64 {
                        let j = ((rang - 1) % 256) as u8;
                        assert_eq!(p.disponible_rx_oem(BAIL), Ok(Some(rang)));
                        assert_eq!(p.disponible_rx_oem(ANCIEN), Err(Erreur::Liaison));
                        assert_eq!(p.prod_rx, rang - 1);
                        let pret = p.preter_rx(BAIL).unwrap();
                        let alx = profil == Profil::AlxB0;
                        assert_eq!((pret.serie, pret.index), (rang, j));
                        assert_eq!(pret.longueur, if alx { 8 } else { 16 });
                        let adresse = 0x200000 + 2048 * u64::from(j);
                        assert_eq!(pret.octets[..8], adresse.to_le_bytes());
                        assert_eq!(pret.octets[8..], [0; 8]);

                        // RX 1 se termine avant tout TX. Dès le deuxième prêt,
                        // un crédit TX reste engagé jusqu'à la fin des deux tours.
                        if rang == 2 {
                            tx = Some(p.emettre(BAIL, 0, &arp(true), &mut [0; 60]).unwrap());
                        }
                        let du = u64::from(tx.is_some());
                        let sans_fin = if alx { [0; 16] } else { pret.octets };
                        assert_eq!(p.recevoir(BAIL, j, rang, &sans_fin, &[]), Ok(Rx::Attente));
                        assert_eq!(p.disponible_rx_oem(BAIL), Ok(None));
                        assert_eq!(p.preter_rx(BAIL), Err(Erreur::Plein));
                        assert_eq!(p.en_vol_ram(), [du, 1]);

                        // Décaler les longueurs au second passage d'une case.
                        let cas = CAS[((rang - 1 + (rang - 1) / 256) % 4) as usize];
                        let n = usize::from(cas.0);
                        let d = fin(profil, j, cas.0);
                        assert_eq!(p.recevoir(BAIL, j, rang, &d, &udp(cas)[..n]), Ok(Rx::Trame(n)));
                        assert_eq!(p.en_vol_ram(), [du, 0]);
                        assert_eq!((p.cons_rx, p.prod_rx), (rang, rang));
                    }
                    assert_eq!(p.disponible_rx_oem(BAIL), Ok(Some(514)));
                    let tx = tx.unwrap();
                    assert_eq!((tx.index, tx.serie), (0, 1));
                    if profil == Profil::AlxB0 {
                        assert_eq!(p.cons_alx(BAIL, 1, 1), Ok(1));
                    } else {
                        let mut dd = tx.octets;
                        dd[12] = 1;
                        assert_eq!(p.dd_intel(BAIL, 0, 1, &dd), Ok(1));
                    }
                    assert_eq!(p.en_vol_ram(), [0, 0]);
                    assert_eq!(p.retirer(BAIL), Ok(Etat::Retire));
                    assert_eq!(p.disponible_rx_oem(BAIL), Err(Erreur::Etat));
                }
            }

            #[test]
            fn meme_index_et_meme_descripteur_ne_valent_pas_un_rang() {
                for (profil, id) in PROFILS {
                    let mut p = pret(profil, id);
                    p.confirmer_oem(BAIL, p.lien).unwrap();
                    for rang in 1..=256u64 {
                        let rx = p.preter_rx(BAIL).unwrap();
                        let d = fin(profil, rx.index, 60);
                        assert_eq!(p.recevoir(BAIL, rx.index, rang, &d, &arp(false)), Ok(Rx::Trame(60)));
                    }
                    let rx = p.preter_rx(BAIL).unwrap();
                    assert_eq!((rx.index, rx.serie), (0, 257));
                    let ancien = fin(profil, 0, 60);
                    assert_eq!(p.recevoir(BAIL, 0, 1, &ancien, &arp(false)), Err(Erreur::Quarantaine));
                    assert_eq!(p.en_vol_ram(), [0, 1]);
                    assert_eq!(p.disponible_rx_oem(BAIL), Err(Erreur::Etat));
                    assert_eq!(p.retirer(BAIL), Ok(Etat::Quarantaine));
                }
            }

            #[test]
            fn perte_avec_rx_seul_ne_libere_pas_le_pret() {
                for (profil, id) in PROFILS {
                    let mut p = pret(profil, id);
                    p.confirmer_oem(BAIL, p.lien).unwrap();
                    let rx = p.preter_rx(BAIL).unwrap();
                    assert_eq!(p.recevoir(BAIL, rx.index, rx.serie, &[0; 16], &[]), Ok(Rx::Attente));
                    assert_eq!(p.disponible_rx_oem(BAIL), Ok(None));
                    assert_eq!(p.lien(BAIL, [0; 2], 0), Ok(Lien::Coupe));
                    assert_eq!(p.disponible_rx_oem(BAIL), Err(Erreur::Etat));
                    assert_eq!(p.preter_rx(BAIL), Err(Erreur::Etat));
                    assert_eq!(p.retirer(BAIL), Ok(Etat::Quarantaine));
                    assert_eq!(p.en_vol_ram(), [0, 1]);
                }
            }

            #[test]
            fn consultation_sans_reservation_et_epuisement_sans_bouclage() {
                for (profil, id) in PROFILS {
                    let mut p = pret(profil, id);
                    p.confirmer_oem(BAIL, p.lien).unwrap();
                    assert_eq!(p.disponible_rx_oem(BAIL), Ok(Some(1)));
                    assert_eq!(p.lien(BAIL, [0; 2], 0), Ok(Lien::Coupe));
                    assert_eq!(p.preter_rx(BAIL), Err(Erreur::Etat));
                    assert_eq!(p.disponible_rx_oem(BAIL), Err(Erreur::Etat));
                    assert_eq!(p.en_vol_ram(), [0, 0]);

                    // Borne arithmétique seule, sans simuler 2^64 dépôts.
                    let mut p = pret(profil, id);
                    p.confirmer_oem(BAIL, p.lien).unwrap();
                    p.prod_rx = u64::MAX;
                    p.cons_rx = u64::MAX;
                    assert_eq!(p.disponible_rx_oem(BAIL), Err(Erreur::Etat));
                    assert_eq!(p.preter_rx(BAIL), Err(Erreur::Etat));
                    assert_eq!(p.prod_rx, u64::MAX);
                }
            }
        }

        fn retour(profil: Profil, n: u16) -> [u8; 16] {
            let mut d = [0; 16];
            if profil == Profil::AlxB0 {
                d[2] = 1;
                d[15] = 0x80;
            } else {
                d[8] = 3;
            }
            d[12..14].copy_from_slice(&n.to_le_bytes());
            d
        }

        #[test]
        fn aucun_pret_avant_confirmation_et_un_engagement_par_sens() {
            for (profil, id) in PROFILS {
                let mut p = pret(profil, id);
                let mut tampon = [0xcc; 61];
                assert_eq!(p.confirmer_oem(ANCIEN, p.lien), Err(Erreur::Liaison));
                assert_eq!(p.confirmer_oem(BAIL, Lien::Coupe), Err(Erreur::Etat));
                assert_eq!(p.preter_rx(BAIL), Err(Erreur::Etat));
                assert_eq!(p.emettre(BAIL, 0, &arp(true), &mut tampon), Err(Erreur::Etat));
                p.confirmer_oem(BAIL, p.lien).unwrap();
                assert_eq!(p.confirmer_oem(BAIL, p.lien), Err(Erreur::Etat));
                assert_eq!(p.preter_rx(ANCIEN), Err(Erreur::Liaison));
                assert_eq!(p.emettre(ANCIEN, 0, &arp(true), &mut tampon), Err(Erreur::Liaison));
                assert_eq!(p.emettre(BAIL, 0, &arp(false), &mut tampon), Err(Erreur::Filtre));
                assert_eq!(tampon, [0xcc; 61]);
                assert_eq!(p.en_vol_ram(), [0, 0]);
                let tx = p.emettre(BAIL, 0, &arp(true), &mut tampon).unwrap();
                assert_eq!(tampon[..60], arp(true));
                assert_eq!(tampon[60], 0xcc);
                assert_eq!(p.emettre(BAIL, 1, &arp(true), &mut tampon), Err(Erreur::Plein));
                let rx = p.preter_rx(BAIL).unwrap();
                assert_eq!(rx.longueur, if profil == Profil::AlxB0 { 8 } else { 16 });
                assert_eq!(p.preter_rx(BAIL), Err(Erreur::Plein));
                assert_eq!(p.recevoir(BAIL, rx.index, rx.serie, &[0; 16], &[]), Ok(Rx::Attente));
                assert_eq!(p.en_vol_ram(), [1, 1]);
                if profil == Profil::AlxB0 {
                    assert_eq!(p.cons_alx(BAIL, 1, tx.serie), Ok(1));
                } else {
                    let mut dd = tx.octets;
                    assert_eq!(p.dd_intel(BAIL, tx.index, tx.serie, &dd), Ok(0));
                    dd[12] = 1;
                    assert_eq!(p.dd_intel(BAIL, tx.index, tx.serie, &dd), Ok(1));
                }
                assert_eq!(p.en_vol_ram(), [0, 1]);
                let d = retour(profil, if profil == Profil::AlxB0 { 64 } else { 60 });
                assert_eq!(p.recevoir(ANCIEN, rx.index, rx.serie, &d, &arp(false)), Err(Erreur::Liaison));
                assert_eq!(p.en_vol_ram(), [0, 1]);
                assert_eq!(p.recevoir(BAIL, rx.index, rx.serie, &d, &arp(false)), Ok(Rx::Trame(60)));
                assert_eq!(p.en_vol_ram(), [0, 0]);
                assert_eq!(p.retirer(BAIL), Ok(Etat::Retire));
            }
        }

        #[test]
        fn desaccord_de_taille_fcs_ou_destination_conserve_le_pret() {
            for (profil, id) in PROFILS {
                let avec_fcs = profil == Profil::AlxB0;
                let n = if avec_fcs { 64 } else { 60 };
                let mut tiers = arp(false);
                tiers[5] ^= 1;
                for (taille, copie) in [(if avec_fcs { 60 } else { 64 }, arp(false)), (n + 1, arp(false)), (n, tiers)] {
                    let mut p = pret(profil, id);
                    p.confirmer_oem(BAIL, p.lien).unwrap();
                    p.preter_rx(BAIL).unwrap();
                    let d = retour(profil, taille);
                    assert_eq!(p.recevoir(BAIL, 0, 1, &d, &copie), Err(Erreur::Quarantaine));
                    assert_eq!(p.en_vol_ram(), [0, 1]);
                    assert_eq!(p.retirer(BAIL), Ok(Etat::Quarantaine));
                }
            }
        }
    }

    fn image(id: u32, pair: u32, distant: u32, resolution: u32) -> Instantane {
        Instantane([
            id >> 16, id & 0xffff, 0x24, 0x24, 0x1000, 0x1e1, pair, 0x200,
            distant, resolution, id >> 16, id & 0xffff, 0x24,
        ])
    }

    #[test]
    fn choix_cuivre_et_champs_mac_sans_activation() {
        for (profil, id) in PROFILS {
            for (pair, distant, tgp, alx, mbits, mac_alx) in [
                (0x4041, 0, 0x03, 0x2800, 10, 0x0010_1ce0),
                (0x4141, 0, 0x43, 0x6800, 100, 0x0010_1ce0),
                (0x4141, 0x3800, 0x83, 0xa800, 1_000, 0x0020_1ce0),
            ] {
                let attendu = Lien::Actif { mbits, duplex: true };
                let alx_b0 = profil == Profil::AlxB0;
                let lecture = image(id, pair, distant, if alx_b0 { alx } else { tgp });
                let mut p = ouvrir(profil);
                assert_eq!(p.sonder_automatique(BAIL, id, &lecture), Err(Erreur::Etat));
                p.soumettre_anneaux(BAIL, |_| true).unwrap();
                for tiers in [
                    Binding { owner: 92, ..BAIL },
                    Binding { incarnation: 6, ..BAIL },
                    Binding { epoch: 4, ..BAIL },
                    Binding { boot: [3; 16], ..BAIL },
                ] {
                    assert_eq!(p.sonder_automatique(tiers, id, &lecture), Err(Erreur::Liaison));
                    assert_eq!(p.lien, Lien::Coupe);
                }
                assert_eq!(p.sonder_automatique(BAIL, id, &lecture), Ok(attendu));
                assert_eq!(p.sonder_automatique(BAIL, id, &lecture), Err(Erreur::Etat));
                let champs: &[(u16, u32, u32)] = if alx_b0 {
                    &[(0x1480, 0x0630_fcef, mac_alx)]
                } else {
                    &[(0x5008, 0x8000, 0x8000), (0x100, u32::MAX, 0x0400_0000),
                      (0x400, u32::MAX, 0x0004_00f8)]
                };
                for (i, &valeur) in champs.iter().enumerate() {
                    let c = preparation_mac(profil, p.lien, i).unwrap().unwrap();
                    assert_eq!((c.offset, c.masque, c.bits), valeur);
                }
                assert_eq!(preparation_mac(profil, p.lien, champs.len()), Ok(None));
                assert_eq!((p.prod_tx, p.prod_rx), (0, 0));
                assert_eq!(p.retirer(BAIL), Ok(Etat::Retire));
            }
        }
    }

    #[test]
    fn aucune_substitution_au_mode_resolu() {
        for (profil, id) in PROFILS {
            let alx = profil == Profil::AlxB0;
            for (pair, tgp, pssr, mbits) in [
                (0x4021, 0x02, 0x0800, 10),
                (0x4081, 0x42, 0x4800, 100),
                // 100 half est prioritaire sur 10 full. Pas de repli implicite.
                (0x40c1, 0x42, 0x4800, 100),
            ] {
                let lecture = image(id, pair, 0, if alx { pssr } else { tgp });
                assert_eq!(lecture.interpreter(profil, id), Some(Lien::Actif { mbits, duplex: false }));
                assert_eq!(lecture.automatique(profil, id), None);
            }
            let cent = if alx { 0x6800 } else { 0x43 };
            let mut lecture = image(id, 0x4141, 0, cent);
            lecture.0[2] = 0;
            assert!(lecture.interpreter(profil, id).is_some());
            assert_eq!(lecture.automatique(profil, id), None);
            assert_eq!(lecture.apres_coupure(profil, id), Some(Lien::Actif { mbits: 100, duplex: true }));
            lecture.0[3] = 0;
            assert_eq!(lecture.apres_coupure(profil, id), None);
            lecture.0[3] = 0x24;
            lecture.0[2] = 0x24;
            assert_eq!(lecture.apres_coupure(profil, id), None);
            assert_eq!(image(id, 0x4141, 0x3800, cent).automatique(profil, id), None);
            let autre = if alx { 0x1234_a5bc } else { 0x3456_789b };
            assert_eq!(image(autre, 0x4141, 0, cent).automatique(profil, autre), None);
            assert_eq!(image(id, 0x4141, 0, cent).automatique(Profil::I82574L, id), None);
        }
    }

    #[test]
    fn refus_definitif_sur_observation_incertaine() {
        for (profil, id) in PROFILS {
            let alx = profil == Profil::AlxB0;
            let nominal = image(id, 0x4141, 0, if alx { 0x6800 } else { 0x43 });
            for (i, valeur) in [
                (0, 0x123), (1, 0x456), (2, 0), (2, 0x34), (3, 0), (4, 0x1200),
                (5, 0x141), (6, 0x4001), (6, 0x0141), (6, 0x6141), (6, 0x1_4141),
                (7, 0), (8, 0x0800), (8, 0x8000),
                (9, if alx { 0x2800 } else { 3 }),
                (9, if alx { 0x4800 } else { 0x42 }),
                (9, if alx { 0x6000 } else { 0x41 }),
                (9, if alx { 0xe800 } else { 0xc3 }),
                (10, 0x123), (11, 0x456), (12, 0), (12, u32::MAX),
            ] {
                let mut lecture = nominal;
                lecture.0[i] = valeur;
                let mut p = ouvrir(profil);
                p.soumettre_anneaux(BAIL, |_| true).unwrap();
                assert_eq!(p.sonder_automatique(BAIL, id, &lecture), Err(Erreur::Quarantaine));
                assert_eq!(p.sonder_automatique(BAIL, id, &nominal), Err(Erreur::Etat));
                assert_eq!(p.preter_rx(BAIL), Err(Erreur::Etat));
                assert_eq!(p.retirer(BAIL), Ok(Etat::Quarantaine));
            }
        }
    }

    #[test]
    fn aucune_dette_avant_accord_ni_reouverture_apres_perte() {
        for (profil, id) in PROFILS {
            let cent = if profil == Profil::AlxB0 { 0x6800 } else { 0x43 };
            let lecture = image(id, 0x4141, 0, cent);
            #[cfg(not(oem_novanet_ram))]
            let trame = {
                let mut trame = [0; 60];
                trame[..6].fill(4);
                trame[6..12].fill(2);
                trame[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
                trame
            };
            #[cfg(oem_novanet_ram)]
            let trame = dialogue::arp(true);
            let refuse = |p: &mut Port| {
                let mut tampon = [0xa5; 60];
                assert_eq!(p.emettre(BAIL, 0, &trame, &mut tampon), Err(Erreur::Etat));
                assert_eq!(tampon, [0xa5; 60]);
                assert_eq!(p.preter_rx(BAIL), Err(Erreur::Etat));
                assert_eq!((p.prod_tx, p.prod_rx), (0, 0));
            };
            let mut p = ouvrir(profil);
            p.soumettre_anneaux(BAIL, |_| true).unwrap();
            refuse(&mut p);
            p.sonder_automatique(BAIL, id, &lecture).unwrap();
            assert_eq!(p.lien(BAIL, [0; 2], 0), Ok(Lien::Coupe));
            refuse(&mut p);
            assert_eq!(p.sonder_automatique(BAIL, id, &lecture), Err(Erreur::Etat));
            assert_eq!(p.lien(BAIL, [0x24; 2], cent), Err(Erreur::Quarantaine));
            refuse(&mut p);
            // Une perte ne solde pas les engagements déjà pris.
            let mut p = ouvrir(profil);
            p.soumettre_anneaux(BAIL, |_| true).unwrap();
            p.sonder_automatique(BAIL, id, &lecture).unwrap();
            #[cfg(oem_novanet_ram)]
            p.confirmer_oem(BAIL, p.lien).unwrap();
            let mut tampon = [0xa5; 60];
            assert_eq!(p.emettre(BAIL, 0, &trame, &mut tampon).unwrap().serie, 1);
            assert_eq!(tampon, trame);
            assert_eq!(p.preter_rx(BAIL).unwrap().serie, 1);
            assert_eq!(p.lien(BAIL, [0; 2], 0), Ok(Lien::Coupe));
            assert_eq!(p.emettre(BAIL, 1, &trame, &mut tampon), Err(Erreur::Etat));
            assert_eq!(p.preter_rx(BAIL), Err(Erreur::Etat));
            assert_eq!((p.prod_tx, p.cons_tx, p.prod_rx, p.cons_rx), (1, 0, 1, 0));
            assert_eq!(p.retirer(BAIL), Ok(Etat::Quarantaine));
            // La voie historique ne confère pas l'accord de ce profil privé.
            let mut p = ouvrir(profil);
            p.soumettre_anneaux(BAIL, |_| true).unwrap();
            p.sonder_initial(BAIL, id, &lecture).unwrap();
            refuse(&mut p);
        }
    }
}
