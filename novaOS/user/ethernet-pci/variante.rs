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
            if avant > u32::from(u16::MAX)
                || avant & 0x400 == 0
                || ecrit != avant & !0x400
                || ecrit != u32::from(o.commande_pci)
            {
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

/// Contrat du canal privé seulement. Le gestionnaire garde les pages tant
/// qu'il n'a pas lui-même vérifié les invalidations et reçu la clôture.
pub const MAC_EXCLUSIF: u16 = 1;
pub const PHY_EXCLUSIF: u16 = 2;
pub const DOMAINE_DEDIE: u16 = 4;
pub const IRQ_DEDIEE_MASQUEE: u16 = 8;
pub const TRANSACTIONS_DRAINEES: u16 = 16;
pub const IRQ_PURGEE: u16 = 32;
pub const TRADUCTIONS_INVALIDEES: u16 = 64;
pub const PAGES_BORNEES: u16 = 128;

/// Deux réponses consécutives à [18, version, retrait, passage], sur le
/// canal exclusif du bail. Les registres complètent les preuves du courtier.
pub fn confirmer_repos(
    profil: Profil,
    bail: ethernet_v1::Binding,
    phy: u32,
    retrait: bool,
    lectures: [&[u8]; 2],
) -> Result<(), Erreur> {
    let variante = match profil {
        Profil::AlxB0 => 1,
        Profil::I219Tgp => 2,
        Profil::I82574L => return Err(Erreur::Etat),
    };
    let commun = MAC_EXCLUSIF
        | PHY_EXCLUSIF
        | DOMAINE_DEDIE
        | IRQ_DEDIEE_MASQUEE
        | TRANSACTIONS_DRAINEES
        | IRQ_PURGEE;
    let requis = commun
        | if retrait {
            TRADUCTIONS_INVALIDEES
        } else {
            PAGES_BORNEES
        };
    for (i, b) in lectures.into_iter().enumerate() {
        if b.len() != 100
            || b[..4] != [1, retrait as u8, i as u8, variante]
            || b[4..20] != bail.boot
            || bail.boot == [0; 16]
            || b[3..] != lectures[0][3..]
        {
            return Err(Erreur::Quarantaine);
        }
        for (octets, id) in b[20..60].chunks_exact(8).zip([
            bail.port,
            bail.owner,
            bail.channel,
            bail.incarnation,
            bail.epoch,
        ]) {
            if id == 0 || octets != id.to_le_bytes() {
                return Err(Erreur::Quarantaine);
            }
        }
        let mot = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        // PCI Command, preuves, PHY, masque effectif, RX, TX, MAC,
        // état d'activité, état PCH, EXTCNF_CTRL et FFLT_DBG.
        if mot(60) & 7 != 2
            || mot(60) >> 16 != u32::from(requis)
            || matches!(phy >> 4, 0 | 0x0fff_ffff)
            || mot(64) != phy
            || mot(68) != 0
        {
            return Err(Erreur::Quarantaine);
        }
        let pch = if profil == Profil::AlxB0 {
            if mot(72) & (1 << 31) != 0
                || mot(76) & (1 << 5) != 0
                || mot(80) & 3 != 0
                || b[88..] != [0; 12]
            {
                return Err(Erreur::Quarantaine);
            }
            None
        } else {
            // Lire IMS, et non le registre de commande IMC.
            if (mot(72) | mot(76)) & 2 != 0
                || mot(80) != 0
                || mot(88) > 0xffff
                || mot(92) == u32::MAX
                || mot(92) & 0x20 == 0
                || mot(96) == u32::MAX
                || mot(96) & 0x1000 == 0
            {
                return Err(Erreur::Quarantaine);
            }
            Some(mot(88) as u16)
        };
        repos_avant_reset(profil, mot(84), pch)?;
    }
    Ok(())
}
