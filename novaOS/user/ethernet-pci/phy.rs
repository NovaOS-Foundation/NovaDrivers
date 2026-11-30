// SPDX-License-Identifier: MIT
//! Propositions Clause 22 pour la page standard. Seul le courtier propriétaire
//! peut les exécuter. Son propre filtre vérifie l'offset, l'opération et la valeur.
use crate::{registres, selection::Profil, silicium::Erreur};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LectureAnnonce {
    pub bar: u16,
    pub commandes: [u32; 3],
}

fn adresse(p: Profil) -> u32 {
    match p {
        Profil::I219Tgp => 2, // Page standard du PHY HV.
        Profil::I82574L => 1,
        Profil::AlxB0 => 0, // Le MAC ALX possède son PHY Clause 22 intégré.
    }
}
fn commande(p: Profil, indice: u8, ecriture: Option<u16>) -> u32 {
    let controle = match p {
        // Horloge lente conservée durant le réveil. Utiliser un préambule complet.
        Profil::AlxB0 => 0x0780_0000 | if ecriture.is_none() { 1 << 21 } else { 0 },
        _ => adresse(p) << 21 | if ecriture.is_some() { 1 << 26 } else { 2 << 26 },
    };
    controle | u32::from(indice) << 16 | u32::from(ecriture.unwrap_or(0))
}

pub fn lire_annonce(p: Profil) -> LectureAnnonce {
    LectureAnnonce {
        bar: if p == Profil::AlxB0 { 0x1414 } else { 0x20 },
        commandes: [0, 4, 9].map(|i| commande(p, i, None)),
    }
}

/// Seule écriture permise : redémarrer l'auto-négociation en préservant
/// l'annonce et les champs BMCR validés, sans reset ni changement de page.
pub fn relancer(p: Profil, bmcr: u16, annonce: u16, gigabit: u16) -> Result<u32, Erreur> {
    let valeur = registres::relancer_negociation(bmcr, annonce, gigabit)?;
    Ok(commande(p, 0, Some(valeur)))
}
