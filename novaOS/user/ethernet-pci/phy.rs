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

/// Relecture du registre de commande sur la page Clause 22 déjà attribuée.
/// Une réponse encore occupée ne contient pas de donnée utilisable.
pub fn donnee_lue(p: Profil, registre: u8, retour: u32) -> Result<Option<u16>, Erreur> {
    if registre > 31 || retour == u32::MAX {
        return Err(Erreur::Identite);
    }
    let demande = commande(p, registre, None);
    let conforme = match p {
        Profil::AlxB0 => {
            if retour & (1 << 27) != 0 {
                return Ok(None);
            }
            // START peut être auto-effacé. Vérifier mode, horloge, opération et registre.
            let champs = (1 << 30) | (7 << 24) | (1 << 22) | (1 << 21) | (31 << 16);
            retour & champs == demande & champs
        }
        Profil::I219Tgp | Profil::I82574L => {
            if retour & (1 << 28) == 0 {
                return Ok(None);
            }
            retour & (1 << 30) == 0 && retour & 0x0fff_0000 == demande
        }
    };
    if conforme {
        Ok(Some(retour as u16))
    } else {
        Err(Erreur::Etat)
    }
}

/// Seule écriture permise : redémarrer l'auto-négociation en préservant
/// l'annonce et les champs BMCR validés, sans reset ni changement de page.
pub fn relancer(p: Profil, bmcr: u16, annonce: u16, gigabit: u16) -> Result<u32, Erreur> {
    let valeur = registres::relancer_negociation(bmcr, annonce, gigabit)?;
    Ok(commande(p, 0, Some(valeur)))
}
