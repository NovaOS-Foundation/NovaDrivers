// SPDX-License-Identifier: MIT
#![no_std]
pub(crate) use ethernet_v1::wire;
pub mod domaine;
#[path = "../killer-e2400/profil.rs"]
pub mod geometrie;
pub mod phy;
pub mod port;
pub mod registres;
pub mod selection;
pub mod silicium;
pub mod variante;
pub mod producteur;
