// SPDX-License-Identifier: MIT
//! Contrôles supplémentaires des variantes. Les observations sont fournies par le
//! courtier de l'incarnation. Ces vérifications ne créent ni droit matériel ni preuve IOMMU.
use super::{selection::Profil, silicium::Erreur};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    IntxExclusive,
    MsiRemappe,
    MsixRemappe,
}

pub struct Observations {
    pub bar0_octets: u32,
    pub commande_pci: u16,
    pub route: Route,
    pub phy_attendu: u32,
    pub phy_lu: [u32; 2],
    pub proprietaire_phy: bool,
    pub extcnf_ctrl: u32,
    pub fflt_dbg: u32,
    /// Échantillon initial et valeur soumise par le courtier privé de cette
    /// incarnation, pendant la remise exclusive. Le dernier échantillon est
    /// commande_pci (ALX) ou extcnf_ctrl (TGP).
    pub transition: Option<[u32; 2]>,
}

/// Au montage, le courtier a une route dédiée et le domaine reste fermé à BME.
/// Deux lectures ID1/ID2 sont rapprochées de l'identité admise par le courtier.
pub fn examiner(p: Profil, o: &Observations) -> Result<(), Erreur> {
    let borne = match p {
        Profil::AlxB0 => 0x1608,
        Profil::I219Tgp => 0x5f08,
        Profil::I82574L => 0x5408,
    };
    // Le profil à une file ne possède pas de bail sur la table ni le PBA MSI-X.
    if o.bar0_octets < borne
        || o.commande_pci & 7 != 2
        || o.route == Route::MsixRemappe
        || !o.proprietaire_phy
    {
        return Err(Erreur::Etat);
    }
    if o.phy_attendu >> 4 == 0
        || o.phy_attendu >> 4 == 0x0fff_ffff
        || o.phy_lu != [o.phy_attendu; 2]
    {
        return Err(Erreur::Identite);
    }
    // Une ligne INTx dédiée doit être livrable. Sur les Killer B0 concernés,
    // maintenir aussi INTX_DISABLE à zéro quand MSI est utilisé (quirk PCI).
    if (o.route == Route::IntxExclusive || p == Profil::AlxB0) && o.commande_pci & (1 << 10) != 0 {
        return Err(Erreur::Etat);
    }
    if p == Profil::I219Tgp
        && (o.extcnf_ctrl == u32::MAX
            || o.extcnf_ctrl & 0x20 == 0
            || o.fflt_dbg == u32::MAX
            || o.fflt_dbg & 0x1000 == 0)
    {
        return Err(Erreur::Etat);
    }
    match (p, o.transition) {
        (Profil::AlxB0, Some([avant, ecrit])) => {
            // Refuser tout changement de décodage, BME ou autre fonction. Le
            // courtier doit avoir masqué les sources avant de rendre INTx livrable.
            if avant > u32::from(u16::MAX) || ecrit != avant & !0x400
                || ecrit != u32::from(o.commande_pci) {
                return Err(Erreur::Etat);
            }
        }
        (Profil::I219Tgp, Some([avant, ecrit])) => {
            if avant & 0x20 != 0 || ecrit != avant | 0x20 || ecrit != o.extcnf_ctrl {
                return Err(Erreur::Etat);
            }
        }
        (Profil::I82574L, None) => {}
        _ => return Err(Erreur::Etat),
    }
    Ok(())
}

/// Un statut local peut interdire un reset. Même favorable il ne prouve pas
/// le drainage DMA et ne suffit jamais à rendre les pages au gestionnaire.
pub fn repos_avant_reset(
    p: Profil,
    mac: u32,
    statut_anneaux_pch: Option<u16>,
) -> Result<(), Erreur> {
    if mac == u32::MAX {
        return Err(Erreur::Quarantaine);
    }
    let inactif = match p {
        Profil::AlxB0 => mac & 15 == 0 && statut_anneaux_pch.is_none(),
        Profil::I219Tgp => mac & 0x80000 == 0 && statut_anneaux_pch.is_some_and(|s| s & 0x100 == 0),
        Profil::I82574L => mac & 0x80000 == 0 && statut_anneaux_pch.is_none(),
    };
    if inactif {
        Ok(())
    } else {
        Err(Erreur::Quarantaine)
    }
}
