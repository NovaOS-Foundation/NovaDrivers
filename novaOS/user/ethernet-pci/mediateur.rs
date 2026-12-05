// SPDX-License-Identifier: MIT
//! Client du courtier privé. Chaque échange est borné par le délai du Canal.
//! Ce canal distinct des capacités applicatives ne possède aucune opération MMIO libre.
use crate::{
    canal::{Canal, require},
    commun::Backend,
    runtime::*,
};
use ethernet_pci::{
    port::{Descripteur, Port},
    registres,
    selection::{self, Profil, Selection},
    silicium::Rx,
};
use ethernet_v1::{
    Binding,
    wire::{FRAME, LIMIT},
};

pub const NIC: u64 = 0x4554485043490002;
#[derive(Clone, Copy)]
struct Attente {
    id: u8,
    n: usize,
    octets: [u8; FRAME],
}
impl Attente {
    const VIDE: Self = Self {
        id: 0,
        n: 0,
        octets: [0; FRAME],
    };
}

fn lire(c: Canal, op: u8) -> Result<ReceiveV1> {
    c.envoyer(NIC, &[op])?;
    c.recevoir(NIC)
}
fn reponse(c: Canal) -> Result<()> {
    let r = c.recevoir(NIC)?;
    require(r.len == 1 && r.payload[0] == 0)
}
fn commande(c: Canal, bytes: &[u8]) -> Result<()> {
    c.envoyer(NIC, bytes)?;
    reponse(c)
}

pub struct Adaptateur {
    c: Canal,
    p: Port,
    profil: Profil,
    bail: Binding,
    prepares: [Attente; LIMIT],
    tete: usize,
    nombre: usize,
    a_notifier: u8,
    lien_initial: ethernet_pci::silicium::Lien,
    phy: u32,
}

impl Adaptateur {
    pub fn ouvrir(c: Canal, bail: Binding) -> Result<Self> {
        let r = lire(c, 1)?;
        require(r.len == 66)?;
        let b = &r.payload[..66];
        let ident = crate::dword(&b[1..]);
        let Selection::Modele(profil) = selection::choisir(
            crate::dword(&b[6..]),
            ident as u16,
            (ident >> 16) as u16,
            b[5],
        ) else {
            return Err(DENIED);
        };
        let p = crate::ouvrir(b, bail)?;
        let mut a = Self {
            c,
            p,
            profil,
            bail,
            prepares: [Attente::VIDE; LIMIT],
            tete: 0,
            nombre: 0,
            a_notifier: 0,
            lien_initial: ethernet_pci::silicium::Lien::Coupe,
            phy: 0,
        };
        let v = lire(c, 14)?;
        let b = &v.payload[..v.len as usize];
        let transition = match (profil, b) {
            (Profil::I82574L, [1, ..]) if b.len() == 29 => None,
            (Profil::I219Tgp | Profil::AlxB0, [2, ..]) if b.len() == 37 => {
                Some([crate::dword(&b[29..]), crate::dword(&b[33..])])
            }
            _ => return Err(REFUSED),
        };
        require(b[8] <= 1)?;
        use ethernet_pci::variante::{Observations, Route, examiner};
        let route = match b[7] {
            1 => Route::IntxExclusive,
            2 => Route::MsiRemappe,
            3 => Route::MsixRemappe,
            _ => return Err(REFUSED),
        };
        examiner(
            profil,
            &Observations {
                bar0_octets: crate::dword(&b[1..]),
                commande_pci: u16::from_le_bytes([b[5], b[6]]),
                route,
                proprietaire_phy: b[8] == 1,
                phy_attendu: crate::dword(&b[9..]),
                phy_lu: [crate::dword(&b[13..]), crate::dword(&b[17..])],
                extcnf_ctrl: crate::dword(&b[21..]),
                fflt_dbg: crate::dword(&b[25..]),
                transition,
            },
        )
        .map_err(|_| REFUSED)?;
        a.phy = crate::dword(&b[9..]);
        a.confirmer_repos(false)?;
        let mut etape = 0;
        while let Some(w) =
            a.p.configuration_anneaux(bail, etape)
                .map_err(|_| REFUSED)?
        {
            let mut msg = [0; 8];
            msg[0] = 10;
            msg[1] = w.bits;
            msg[2..4].copy_from_slice(&w.offset.to_le_bytes());
            msg[4..8].copy_from_slice(&w.valeur.to_le_bytes());
            commande(c, &msg)?;
            etape += 1;
        }
        let lecture = ethernet_pci::phy::lire_annonce(profil);
        let mut demande = [0; 15];
        demande[0] = 11;
        demande[1..3].copy_from_slice(&lecture.bar.to_le_bytes());
        for (octets, valeur) in demande[3..].chunks_exact_mut(4).zip(lecture.commandes) {
            octets.copy_from_slice(&valeur.to_le_bytes());
        }
        c.envoyer(NIC, &demande)?;
        let r = c.recevoir(NIC)?;
        require(r.len == 6)?;
        let w = |i| u16::from_le_bytes(r.payload[i..i + 2].try_into().unwrap());
        let v = ethernet_pci::phy::relancer(profil, w(0), w(2), w(4)).map_err(|_| REFUSED)?;
        let mut relance = [0; 7];
        relance[0] = 12;
        relance[1..3].copy_from_slice(&lecture.bar.to_le_bytes());
        relance[3..].copy_from_slice(&v.to_le_bytes());
        commande(c, &relance)?;
        a.lire_lien(2)?;
        if !matches!(a.p.lien, ethernet_pci::silicium::Lien::Actif { .. }) {
            // Le courtier attend le lien au plus 1 s avant de rendre un nouvel
            // échantillon Clause 22. Aucun tampon RX n'a encore été offert.
            a.lire_lien(15)?;
            if !matches!(a.p.lien, ethernet_pci::silicium::Lien::Actif { .. }) {
                return Err(TIMED_OUT);
            }
        }
        for _ in 0..LIMIT {
            a.armer_rx()?;
        }
        a.lien_initial = a.p.lien;
        let mut etape = 0;
        while let Some(w) = registres::moteurs(profil, a.p.lien, etape).map_err(|_| REFUSED)? {
            let mut m = [0; 12];
            m[0] = 16;
            m[1] = etape as u8;
            m[2..4].copy_from_slice(&w.offset.to_le_bytes());
            m[4..8].copy_from_slice(&w.masque.to_le_bytes());
            m[8..].copy_from_slice(&w.bits.to_le_bytes());
            commande(c, &m)?;
            etape += 1;
        }
        // Demande d'armement. Le courtier doit vérifier à nouveau ses traductions
        // et l'exclusivité avant BME, même si les étapes préparatoires ont réussi.
        commande(c, &[13])?;
        a.lire_lien(2)?;
        Ok(a)
    }

    fn confirmer_repos(&self, retrait: bool) -> Result<()> {
        if self.profil == Profil::I82574L {
            return Ok(());
        }
        let lire = |tour| -> Result<[u8; 128]> {
            self.c.envoyer(NIC, &[18, 1, retrait as u8, tour])?;
            let r = self.c.recevoir(NIC)?;
            require(r.len == 100)?;
            Ok(r.payload)
        };
        let a = lire(0)?;
        let b = lire(1)?;
        ethernet_pci::variante::confirmer_repos(
            self.profil,
            self.bail,
            self.phy,
            retrait,
            [&a[..100], &b[..100]],
        )
        .map_err(|_| REFUSED)
    }

    fn lire_lien(&mut self, operation: u8) -> Result<()> {
        let r = lire(self.c, operation)?;
        require(r.len == 8)?;
        let b = &r.payload;
        self.p
            .lien(
                self.bail,
                [
                    u16::from_le_bytes([b[0], b[1]]),
                    u16::from_le_bytes([b[2], b[3]]),
                ],
                crate::dword(&b[4..]),
            )
            .map_err(|_| REFUSED)?;
        Ok(())
    }

    fn proposition(&self, op: u8, d: Descripteur, taille: u16) -> [u8; 36] {
        let w = registres::producteur(self.profil, op == 3, d.index);
        let mut m = [0; 36];
        m[0] = op;
        m[1] = d.index;
        m[2..10].copy_from_slice(&d.serie.to_le_bytes());
        m[10] = d.longueur;
        m[11..27].copy_from_slice(&d.octets);
        m[27..29].copy_from_slice(&w.offset.to_le_bytes());
        m[29] = w.bits;
        m[30..34].copy_from_slice(&w.valeur.to_le_bytes());
        m[34..36].copy_from_slice(&taille.to_le_bytes());
        m
    }
    fn armer_rx(&mut self) -> Result<()> {
        let d = self.p.preter_rx(self.bail).map_err(|_| REFUSED)?;
        commande(self.c, &self.proposition(4, d, 0))
    }
    fn notifier(&mut self, max: usize) -> u8 {
        let mut restants = self.a_notifier;
        for _ in 0..max {
            if restants == 0 {
                break;
            }
            restants &= restants - 1;
        }
        let rendus = self.a_notifier ^ restants;
        self.a_notifier = restants;
        rendus
    }
    fn cause(&mut self, cause: u32) -> Result<()> {
        let irq = self.p.irq(self.bail, cause).map_err(|_| REFUSED)?;
        if let Some(bits) = irq.acquitter {
            let mut m = [8, 0, 0, 0, 0];
            m[1..].copy_from_slice(&bits.to_le_bytes());
            commande(self.c, &m)?;
        }
        if irq.lien {
            self.lire_lien(2)?;
        }
        Ok(())
    }
}

impl Backend for Adaptateur {
    fn preparer(&mut self, id: usize, frame: &[u8]) -> Result<()> {
        require(id < LIMIT && (14..=FRAME).contains(&frame.len()) && self.nombre < LIMIT)?;
        require(
            !(0..self.nombre).any(|i| self.prepares[(self.tete + i) % LIMIT].id as usize == id),
        )?;
        let v = &mut self.prepares[(self.tete + self.nombre) % LIMIT];
        v.id = id as u8;
        v.octets[..frame.len()].copy_from_slice(frame);
        v.n = frame.len();
        self.nombre += 1;
        Ok(())
    }
    fn publier(&mut self, n: usize) -> Result<()> {
        require(n > 0 && n <= self.nombre)?;
        for _ in 0..n {
            let v = &self.prepares[self.tete];
            let mut sortie = [0; FRAME];
            // Le lien peut avoir remonté depuis l'ouverture. Lecture de l'état propriétaire.
            let (id, taille) = (v.id, v.n);
            let configure = self.lien_initial;
            self.lire_lien(2)?;
            require(self.p.lien == configure)?;
            let d = self
                .p
                .emettre(
                    self.bail,
                    id,
                    &self.prepares[self.tete].octets[..taille],
                    &mut sortie,
                )
                .map_err(|_| REFUSED)?;
            let n = taille.max(60);
            self.c.envoyer(NIC, &self.proposition(3, d, n as u16))?;
            self.c.offrir(1, &sortie[..n])?;
            reponse(self.c)?;
            self.prepares[self.tete].octets[..taille].fill(0);
            self.tete = (self.tete + 1) % LIMIT;
            self.nombre -= 1;
        }
        Ok(())
    }
    fn completions(&mut self, max: usize) -> Result<u8> {
        if self.a_notifier != 0 {
            return Ok(self.notifier(max));
        }
        let mut rendus = 0u8;
        self.c.envoyer(NIC, &[6, max as u8])?;
        let r = self.c.recevoir(NIC)?;
        if r.len == 1 && r.payload[0] == 0 {
            return Ok(0);
        }
        let b = &r.payload[..r.len as usize];
        require(b.len() >= 15 && b[0] == 1)?;
        self.cause(crate::dword(&b[1..]))?;
        let serie = crate::mot(&b[5..]);
        let indice = u16::from_le_bytes([b[13], b[14]]);
        match self.profil {
            Profil::AlxB0 => {
                require(b.len() == 15)?;
                rendus = self
                    .p
                    .cons_alx(self.bail, indice, serie)
                    .map_err(|_| REFUSED)?;
            }
            _ => {
                require(b.len() == 31 && indice <= 255)?;
                rendus |= self
                    .p
                    .dd_intel(self.bail, indice as u8, serie, b[15..].try_into().unwrap())
                    .map_err(|_| REFUSED)?;
            }
        }
        self.a_notifier = rendus;
        Ok(self.notifier(max))
    }
    fn recevoir(&mut self, dst: &mut [u8; FRAME]) -> Result<Option<usize>> {
        let r = lire(self.c, 5)?;
        let b = &r.payload[..r.len as usize];
        if b == [0] {
            return Ok(None);
        }
        require(b.len() == 32 && b[0] == 1)?;
        let n = usize::from(u16::from_le_bytes([b[14], b[15]]));
        require(n <= FRAME)?;
        if n > 0 {
            self.c.prendre(1, &mut dst[..n])?;
        }
        self.cause(crate::dword(&b[1..]))?;
        let rx = self
            .p
            .recevoir(
                self.bail,
                b[13],
                crate::mot(&b[5..]),
                b[16..].try_into().unwrap(),
                &dst[..n],
            )
            .map_err(|_| REFUSED)?;
        if rx != Rx::Attente {
            self.armer_rx()?;
        }
        Ok(match rx {
            Rx::Trame(t) => Some(t),
            _ => None,
        })
    }
    fn fermer(mut self) -> Result<()> {
        let mut etape = 0;
        while let Some(w) = registres::arret(self.profil, etape) {
            let mut m = [0; 12];
            m[0] = 17;
            m[1] = etape as u8;
            m[2..4].copy_from_slice(&w.offset.to_le_bytes());
            m[4..8].copy_from_slice(&w.masque.to_le_bytes());
            m[8..].copy_from_slice(&w.bits.to_le_bytes());
            commande(self.c, &m)?;
            etape += 1;
        }
        let confirmation = self.confirmer_repos(true);
        if self.profil == Profil::I82574L {
            let etat = self.p.retirer(self.bail).map_err(|_| REFUSED)?;
            let doute = u8::from(etat == ethernet_pci::port::Etat::Quarantaine);
            self.c.envoyer(NIC, &[9, doute])?;
            let r = self.c.recevoir(NIC)?;
            require(r.len == 2 && r.payload[..2] == [0, doute])?;
            return confirmation;
        }
        // Message privé sur le canal lié au bail. Une rupture, une ancienne
        // version ou un veto interdit la restitution au gestionnaire.
        let plage = self.p.sceller_rx(self.bail);
        if confirmation.is_err() || self.nombre != 0 || self.a_notifier != 0 || plage.is_none() {
            self.c.envoyer(NIC, &[9, 1])?;
            return Err(REFUSED);
        }
        let [lu, offert] = plage.ok_or(REFUSED)?;
        let mut m = [0; 18];
        m[..2].copy_from_slice(&[19, 1]);
        m[2..10].copy_from_slice(&lu.to_le_bytes());
        m[10..].copy_from_slice(&offert.to_le_bytes());
        self.c.envoyer(NIC, &m)?;
        let r = self.c.recevoir(NIC)?;
        require(r.len == 2 && r.payload[..2] == [0, 0])
    }
}
