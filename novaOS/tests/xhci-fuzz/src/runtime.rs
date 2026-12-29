// SPDX-License-Identifier: MIT
//! Appels système du pilote, servis par le banc à la place du noyau.
pub type Result<T> = core::result::Result<T, u64>;
pub fn value(r: Result<u64>) -> Result<u64> {
    r
}
pub fn config(mot: usize) -> u64 {
    crate::monde::config(mot)
}
pub fn call(op: u64, cle: u64, demande: u64, valeur: u64) -> Result<u64> {
    assert_eq!(op, super::block::PORTAL);
    crate::monde::portail(cle, demande, valeur)
}
pub fn exit(code: u64) -> ! {
    crate::monde::sortir(code)
}
