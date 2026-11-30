//! Sélection pure à partir de la configuration PCI, sans nom de machine ni droit matériel.
#[path = "identifiants.rs"]
mod ids;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Famille {
    Alx,
    E1000e,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profil {
    AlxB0,
    I219Tgp,
    I82574L,
}

impl Profil {
    pub fn famille(self) -> Famille {
        match self {
            Self::AlxB0 => Famille::Alx,
            Self::I219Tgp | Self::I82574L => Famille::E1000e,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Selection {
    Inconnue,
    Reference(Famille),
    Modele(Profil),
}

pub fn choisir(classe: u32, fabricant: u16, produit: u16, revision: u8) -> Selection {
    if classe != 0x020000 {
        return Selection::Inconnue;
    }
    if let Some((_, _, _, p)) = ids::PROFILS
        .iter()
        .find(|&&(v, d, r, _)| (v, d, r) == (fabricant, produit, revision))
    {
        return Selection::Modele(*p);
    }
    match (fabricant, produit, revision) {
        (0x1969, id, _) if ids::ALX.binary_search(&id).is_ok() => {
            Selection::Reference(Famille::Alx)
        }
        (0x8086, id, _) if ids::E1000E.binary_search(&id).is_ok() => {
            Selection::Reference(Famille::E1000e)
        }
        _ => Selection::Inconnue,
    }
}
