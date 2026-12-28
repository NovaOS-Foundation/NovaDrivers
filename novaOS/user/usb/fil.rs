// SPDX-License-Identifier: MIT
//! Demandes du pilote xHCI au noyau, sur le portail matériel privé (PORTAL).
//!
//! `appel(PORTAL, cle, operation << 32 | detail, valeur)`. La clé ne vaut que
//! pour le processus à qui le noyau l'a remise. Aucune adresse physique, aucune
//! BAR et aucun texte ne traversent ce fil. Partagé avec NovaKernel.

/// Registre à la position `detail` : lecture, écriture de 32 ou 64 bits.
pub const LIRE: u32 = 1;
pub const ECRIRE32: u32 = 2;
pub const ECRIRE64: u32 = 3;
/// Page de rang `detail`, dans l'ordre. Rend l'adresse vue du contrôleur ; le
/// pilote la voit à `BASE + rang * 4096`.
pub const PAGE: u32 = 4;
pub const BASE: u32 = 5;
/// Attente d'au moins `valeur` microsecondes, une seconde au plus.
pub const PAUSE: u32 = 6;
/// Attend `detail` ms au plus une interruption autre que `valeur`, ou un
/// ordre. Rend le compte d'interruptions.
pub const ATTENDRE: u32 = 7;
/// Prochain ordre du noyau, ou zéro.
pub const ORDRE: u32 = 8;
/// Fait à consigner : `detail` = nature | slot << 8 | port << 16.
pub const AVIS: u32 = 9;
/// Rapport Boot de huit octets d'un clavier lu (`detail` = slot). Le noyau ne
/// retient que celui d'un clavier qu'il a lui-même admis ou qu'il éprouve.
pub const RAPPORT: u32 = 10;
/// Mot de rang `detail` du journal du noyau, pendant un dépôt accordé.
pub const JOURNAL: u32 = 11;
/// Millisecondes depuis le démarrage.
pub const HEURE: u32 = 12;
/// Mot de rang `detail` de la partition des comptes, dans l'ordre, pendant l'ouverture
/// d'une clé acceptée. Le noyau n'en lit rien : il le remet au service des comptes.
pub const COMPTES_POSER: u32 = 13;
/// Mot de rang `detail` de l'emplacement que l'ordre `O_COMPTES` demande d'écrire.
pub const COMPTES_LIRE: u32 = 14;
/// Rang qui suit le dernier mot : pages à écrire et à relire, un bit par page de 4 Kio. Le
/// noyau y met toutes celles qui changent et toutes celles qui ne sont pas vides.
pub const COMPTES_PAGES: u32 = 256 * 1024 / 8;
/// Mot de rang `detail` de la demande que porte l'ordre `O_FICHIERS` : sens (1 lit,
/// 2 écrit) | nombre de pages << 32, puis leurs numéros, puis, pour écrire, leur contenu.
pub const FICHIERS_LIRE: u32 = 15;
/// Mot de rang `detail` des pages lues, dans l'ordre.
pub const FICHIERS_POSER: u32 = 16;
/// Mot de rang `detail` de la demande que porte l'ordre `O_CLE` : sa longueur, puis elle.
/// Elle va du service des comptes à la clé de sécurité ; ni le noyau ni le pilote ne la lisent.
/// Une demande qui commence par zéro va à la carte à puce de la clé, les autres à FIDO.
pub const CLE_LIRE: u32 = 17;
/// Mot de rang `detail` de la réponse de la clé, dans l'ordre.
pub const CLE_POSER: u32 = 18;
pub const CLE_DEMANDE_MAX: usize = 2048;
pub const CLE_REPONSE_MAX: usize = 4096;
/// Pages au plus par demande.
pub const FICHIERS_LOT: usize = 64;

/// Rangs de `JOURNAL` : longueur du texte, session (aléa), identité GPT du
/// disque de démarrage, version, puis le texte par mots de huit octets.
pub const J_LONGUEUR: usize = 0;
pub const J_SESSION: usize = 1;
pub const J_SESSION_2: usize = 2;
pub const J_DISQUE: usize = 3;
pub const J_DISQUE_2: usize = 4;
pub const J_VERSION: usize = 5;
pub const J_TEXTE: usize = 8;

pub const PAGES_MAX: usize = 512;
pub const ATTENTE_MAX_MS: u32 = 1000;

/// Un ordre = nature | slot << 8 | date << 16. La date, donnée avec la demande,
/// empêche qu'une décision vise un appareil branché depuis dans le même slot.
pub const O_VERROUILLER: u64 = 1;
pub const O_DEVERROUILLER: u64 = 2;
pub const O_ACCEPTER: u64 = 3;
pub const O_REFUSER: u64 = 4;
pub const O_BILAN: u64 = 5;
pub const O_FINIR: u64 = 6;
/// Fait lire un clavier bloqué ; le noyau juge ses frappes.
pub const O_EPROUVER: u64 = 7;
/// Essais du confinement : le pilote joue un programme hostile, cas au-dessus.
pub const O_HOSTILE: u64 = 8;
/// Dépose le journal sur la clé gardée ouverte pour les comptes.
pub const O_JOURNAL: u64 = 9;
/// Écrit l'emplacement 0 (`O_COMPTES`) ou 1 (`O_COMPTES + 1`) des comptes.
pub const O_COMPTES: u64 = 10;
/// Lit ou écrit des pages de la partition des fichiers.
pub const O_FICHIERS: u64 = 12;
/// Porte une demande à la clé de sécurité, ou l'abandonne.
pub const O_CLE: u64 = 13;
pub const O_CLE_ANNULER: u64 = 14;
/// Session verrouillée : examine les appareils nouveaux pour y trouver une clé de sécurité,
/// et rien d'autre (`slot` = 1), ou cesse (0).
pub const O_CLE_CHERCHER: u64 = 15;
/// Vérifie qu'un support est la clé de démarrage, sans en remettre le contenu. Il reste
/// ensuite fermé jusqu'à `O_OUVRIR`, ou est retiré s'il ne l'est pas.
pub const O_RECONNAITRE: u64 = 16;
pub const O_OUVRIR: u64 = 17;

pub const A_PRET: u8 = 1;
/// `valeur` = fonction << 24 | classe, sous-classe, protocole.
pub const A_ARRIVEE: u8 = 2;
/// Clavier bloqué, `valeur` = sa date. Seul le noyau décide de la suite.
pub const A_DEMANDE: u8 = 3;
pub const A_REFUS: u8 = 6;
/// Port ou appareil en défaut, `valeur` = cause : genre << 32 | détail.
pub const A_ECHEC: u8 = 7;
pub const A_DEPART: u8 = 8;
pub const A_VERROU: u8 = 9;
/// `valeur` = hors anneau, orphelins, inconnus, slots perdus (16 bits chacun).
pub const A_BILAN: u8 = 10;
pub const A_ACCORD: u8 = 11;
/// Dernier fait d'un pilote qui abandonne, `valeur` = cause.
pub const A_FAUTE: u8 = 12;
/// Lecture manquée, `valeur` = cause.
pub const A_INCIDENT: u8 = 13;
/// Fabricant << 16 | modèle annoncés par un clavier : pour l'écran d'essai, sans
/// aucun droit attaché, car un appareil annonce ce qu'il veut.
pub const A_IDENTITE: u8 = 14;
/// Clé ou disque bloqué, `valeur` = sa date. Même règle que pour un clavier.
pub const A_DEMANDE_SUPPORT: u8 = 15;
/// Fin d'un dépôt : `valeur` = dossier BOOT | vidage confirmé << 8, ou motif << 16.
pub const A_JOURNAL: u8 = 16;
/// Support reconnu, `valeur` = nombre de secteurs annoncés.
pub const A_SUPPORT: u8 = 17;
/// Comptes entièrement remis au noyau : la clé reste ouverte pour eux.
pub const A_COMPTES: u8 = 18;
/// Fin d'une écriture des comptes : 1 | vidage confirmé << 8, ou motif << 16.
pub const A_COMPTES_ECRITS: u8 = 19;
/// Partition des fichiers trouvée avant la remise des comptes, `valeur` = ses pages de
/// 4 Kio, ou zéro sans partition.
pub const A_FICHIERS: u8 = 20;
/// Fin d'une demande sur les fichiers : même valeur que pour les comptes.
pub const A_FICHIERS_FAITS: u8 = 21;
/// Clé de sécurité prête. Elle ne tape rien : aucun accord n'est demandé.
pub const A_CLE: u8 = 22;
/// Fin d'un échange avec elle : longueur de la réponse, ou motif << 32.
pub const A_CLE_FAITE: u8 = 23;
/// Ce support porte l'identité du disque de démarrage et des comptes. Une copie aussi.
pub const A_RECONNU: u8 = 24;

/// Configuration remise au lancement.
pub const MAGIE: u64 = u64::from_le_bytes(*b"NVUSB260");
pub const C_MAGIE: usize = 0;
pub const C_CLE: usize = 1;
