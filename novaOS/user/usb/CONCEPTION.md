# Pile USB xHCI v0.26.0 · conception

État : proposition de conception, 18 décembre 2026. Aucun code n’est écrit. Aucune campagne QEMU n’est lancée. Aucun matériel physique n’est concerné.

Révisions lues :

| Dépôt | Révision |
|---|---|
| NovaDrivers `origin/main` | `af5747080584ada2f88130b2bdcec0f74b793dea` |
| NovaKernel `origin/main` | `1125e002c50faa0c605ce2cf6ac429963b076989` |
| NovaOS `main` | `e85ae807` |
| NovaSDK | `df8e59a` |

Feuille de route : NovaOS `codex/feuille-de-route-usb-stockage` (`ebdc49d0`). v0.26.0 couvre la pile xHCI complète, les hubs et le branchement à chaud. v0.26.1 couvre le stockage de masse BOT, puis UAS, et les journaux NOVALOGS.

## 1. Point de départ

Aucun pilote xHCI complet n’existe dans les dépôts. L’existant couvre quatre morceaux :

- **Live 6C (Ring 0, NovaKernel `kernel/src/live_usb.rs`, `live_usb/port.rs`).** Le firmware a déjà initialisé les anneaux. Le noyau les reprend après une remise authentifiée. Il publie des Normal TRB et consomme des Transfer Events. Il ne fait ni reset, ni énumération, ni contextes.
- **Clavier 6D.** Les TRB Interrupt IN sont publiés côté noyau (`sched/process/ipc/input.rs`). Le décodage HID tourne en Ring 3 (NovaDrivers `novaOS/user/input/hid.rs`). L’initialisation xHCI de qualification est écrite en Python, côté hôte (NovaOS `tests/input_6d/xhci.py`).
- **BOT (NovaOS `boot/live-6c/bulk.rs`, `courtier.rs`, `test_courtier.rs`).** Ces fichiers fournissent l’encodage CBW/CSW, READ/WRITE/SYNCHRONIZE CACHE(10), le trait `Transport` et le modèle de test hôte.
- **NOVALOGS (NovaOS `boot/novalogs/`).** Ce dossier contient la disposition GPT et FAT32 préallouée, `depot.rs`, et l’observation passive des registres xHCI avec ses tests.

## 2. Architecture

```
            Ring 3                                   Ring 0 (NovaKernel)
 ┌──────────────────────────────────┐        ┌──────────────────────────────┐
 │ gestionnaire-usb  (classes, hubs, │  IPC   │ courtier de ressources       │
 │ sélection de pilotes, politique)  │◄──────►│ (driver_resources::Broker)   │
 ├──────────────────────────────────┤        │  · fenêtres MMIO xHCI        │
 │ pilote-xhci (processus isolé)     │        │  · domaine VT-d dédié + IOVA │
 │  · xhci-noyau : bibliothèque      │        │  · route IRTE → NOTIFY       │
 │    no_std pure (TRB, anneaux,     │        │  · révocation, drainage      │
 │    contextes, automates)          │        └──────────────────────────────┘
 │  · liaison : trait Materiel       │
 └──────────────────────────────────┘
```

### 2.1 `xhci-noyau` : bibliothèque pure dans NovaDrivers

- **Forme.** Bibliothèque `#![no_std]`, sans allocation, sans `unsafe` hors de la couche matérielle. Elle est placée dans `novaOS/libs/xhci/`.
- **Contenu.** TRB typés et vérifiés en lecture, anneaux producteurs avec Link TRB et bit de cycle, anneau d’événements et ERST, DCBAA, contextes Slot/Endpoint/Input (32 et 64 octets selon `HCCPARAMS1.CSZ`).
- **Automates.** Initialisation, port, slot et transfert de contrôle.
- **Accès au matériel.** Il passe uniquement par un trait :

```rust
pub trait Materiel {
    fn lire32(&self, region: Region, off: u32) -> u32;   // Cap / Op / Port / Run / Doorbell
    fn ecrire32(&mut self, region: Region, off: u32, v: u32);
    fn dma(&mut self, octets: usize, align: usize, frontiere: usize) -> Result<Tampon, Refus>; // IOVA + vue CPU
    fn attendre(&mut self, us: u32);
}
```

La bibliothèque ne connaît que des IOVA. Elle n’écrit jamais une adresse qu’elle n’a pas obtenue de `dma()`. Chaque adresse lue dans un événement est vérifiée : elle doit appartenir à un anneau ou à un tampon de la même incarnation. Sinon l’événement est refusé et l’anomalie journalisée.

Cette séparation permet trois liaisons du même code :

1. **Modèle hôte** (`rustc --test`, Darwin arm64 et x86_64). Un faux contrôleur déterministe sert à injecter les fautes.
2. **Banc UEFI QEMU.** Il sert au lot 1, sans modification du noyau (§5).
3. **Processus Ring 3 NovaOS.** Il passe par le courtier noyau (§4) et est réservé aux lots suivants.

### 2.2 `pilote-xhci` et `gestionnaire-usb`

- **`pilote-xhci`** est un exécutable Ring 3 propre au contrôleur. Il détient un seul contrôleur par incarnation. Il expose par IPC des opérations de haut niveau : énumérer, ouvrir un endpoint, soumettre ou annuler un transfert, et des événements de port. Il ne voit jamais d’adresse physique.
- **`gestionnaire-usb`** analyse les descripteurs, applique la politique et associe les classes aux pilotes de classe : HID 6D existant, BOT en v0.26.1, puis CDC-ECM/NCM en v0.30.1. Les hubs sont gérés ici, à partir de la classe Hub, des Route String et des TT.

## 3. Séquences

### 3.1 Reset et initialisation (xHCI 1.2, §4.2)

1. Lire `CAPLENGTH`, `HCSPARAMS1/2/3`, `HCCPARAMS1/2`, `DBOFF` et `RTSOFF`. Refuser `AC64 = 0` si un IOVA dépasse 4 Gio. Parcourir les capacités étendues :
   - **Legacy Support (ID 1)** : prise de possession BIOS/OS, avec un délai de 1 s ;
   - **Supported Protocol (ID 2)** : correspondance entre ports et USB2/USB3.
2. Exécuter `USBCMD.R/S = 0` et attendre `USBSTS.HCH = 1` (16 ms au plus). Puis `USBCMD.HCRST = 1`, attendre `HCRST = 0` et `USBSTS.CNR = 0` (1 s au plus, avec journal et refus en cas de dépassement).
3. Programmer :
   - `CONFIG.MaxSlotsEn = min(HCSPARAMS1.MaxSlots, 32)` ;
   - `DCBAAP`, puis les scratchpads si `HCSPARAMS2` en demande (valeur attendue sous qemu-xhci : 0, à vérifier par le banc) ;
   - `CRCR` avec RCS = 1 ;
   - l’interrupteur 0 : `ERSTSZ = 1`, `ERDP`, `ERSTBA` (dans cet ordre), `IMOD` et `IMAN.IE`.
4. Exécuter `USBCMD.R/S = 1` (et `INTE` dès que la route d’interruption existe), puis attendre `HCH = 0`. Envoyer un **No Op Command** et vérifier le Command Completion Event : c’est le premier critère du lot 1.

### 3.2 Anneaux

- **Anneau de commandes et anneaux de transfert.** Chacun occupe un segment de 4 Kio (256 TRB), sans franchir de frontière de 64 Kio, et se termine par un Link TRB avec `TC = 1`. Le producteur garde le cycle et l’index.
- **Contrôle avant publication.** Un TRB n’est publié qu’après écriture complète. Le bit de cycle est écrit en dernier, puis une barrière `Release` précède la doorbell.
- **Anneau d’événements.** Un segment de 4 Kio est décrit par l’ERST. La consommation se fait par bit de cycle. `ERDP` est mis à jour avec `EHB` à chaque lot.
- **Contrôles du consommateur.** Le type TRB doit être connu. Le pointeur doit appartenir à un anneau connu de l’incarnation. Les codes de complétion sont interprétés de façon exhaustive. Un événement inconnu est journalisé puis ignoré, jamais déréférencé.
- **Reprise des contrôles 6C.** Les contrôles TRB de `live_usb/port.rs` (types, cycle et longueurs) sont repris comme tests de non-régression.

### 3.3 Énumération d’un périphérique (§4.3)

1. Un Port Status Change Event arrive. Lire `PORTSC` : `CCS`, puis le reset (`PR`) en USB2 ou l’attente de `PLS = U0` en USB3. Acquitter les bits RW1C sans toucher `PED` (écrire 0).
2. **Enable Slot** donne le Slot ID.
3. Construire le contexte de sortie, le contexte d’entrée (`A0 | A1`), le Slot Context (vitesse, port racine, Route String, et pour un hub : MTT, Hub, nombre de ports, TT) et l’EP0 (MPS par défaut selon la vitesse).
4. **Address Device** est envoyé deux fois en Full Speed : d’abord avec `BSR = 1`, puis lecture des 8 premiers octets du descripteur Device et **Evaluate Context** pour fixer MPS0. En High Speed et Super Speed, l’adresse est donnée directement.
5. Faire **GET_DESCRIPTOR** Device (18 o), puis Configuration (9 o, puis longueur totale, plafonnée à 4 Kio).
6. Exécuter **SET_CONFIGURATION**, puis **Configure Endpoint** pour les endpoints retenus par le gestionnaire.
7. **Transferts de contrôle.** Setup, Data et Status TRB avec `TRT` et `IOC` sur le Status. Le délai est de 5 s. À expiration, **Stop Endpoint**, puis **Set TR Dequeue Pointer**, puis erreur.
8. **Erreurs.** Un `Stall` déclenche **Reset Endpoint**. Une `USB Transaction Error` a trois tentatives au plus. Un autre code donne un refus et le slot est désactivé.

### 3.4 Hubs

- **Détection et configuration.** Un hub est un périphérique de classe 09h. Le gestionnaire lit le descripteur Hub (USB2 0x29, USB3 0x2A) et met à jour le Slot Context (`Hub = 1`, ports, TT, `MTT`). Pour un hub USB3, il envoie aussi `SET_HUB_DEPTH`.
- **Endpoint de statut.** L’endpoint Interrupt IN signale les ports changés. Chaque port suit le même automate qu’un port racine, à travers des requêtes de classe : `GET_PORT_STATUS`, `SET_FEATURE(PORT_RESET)` et `CLEAR_FEATURE(C_*)`.
- **Descendants.** La Route String est complétée avec 4 bits par niveau, sur 5 niveaux au plus. Un périphérique LS ou FS derrière un hub HS renseigne `TT Hub Slot ID` et `TT Port Number`.

### 3.5 Branchement à chaud et retrait en vol

- **Retrait.** `CSC` avec `CCS = 0` déclenche, pour chaque slot de la branche (descendants d’abord) :
  1. **Stop Endpoint** sur chaque endpoint ;
  2. complétion de tous les transferts en attente avec `Déconnecté` ;
  3. **Disable Slot** et libération des tampons de l’incarnation du slot.

  Un hub retiré emporte toute sa descendance.
- **Garantie.** Aucun tampon DMA n’est réutilisé avant le Command Completion du Disable Slot. Un événement tardif qui désigne un slot libéré est refusé par le contrôle d’appartenance (§3.2).
- **Mort du pilote.** Le courtier noyau révoque les fenêtres et le domaine DMA (`driver_died`). Il remet le contrôleur à l’arrêt (`R/S = 0`, puis `HCRST`) avant de rendre la moindre page. Une nouvelle incarnation repart de §3.1.

## 4. Isolation DMA et besoins noyau

### 4.1 Cible avec l’IOMMU de v0.25.1/v0.25.2

- **Domaine VT-d.** Le xHCI dispose d’un domaine propre. Les seules IOVA projetées sont celles que `Materiel::dma()` a remises à l’incarnation courante : DCBAA, ERST, anneaux, contextes, scratchpads et tampons de transfert.
- **Absence de passerelles.** Il n’y a pas d’identité physique, de RMRR hors de ceux qu’exige le firmware (USB legacy, documentés puis supprimés après la prise de possession), ni de projection partagée avec un autre domaine.
- **Unité VT-d partagée.** Sur le Dynabook, le NVMe partage l’unité VT-d. Les contraintes D1 à D5 de l’admission I219 s’appliquent à l’identique.
- **Interruptions.** Le remappage est obligatoire (une IRTE dédiée, avec vérification du SID). Elles sont relayées en NOTIFY IPC avec masquage et acquittement.

### 4.2 Écarts avec NovaKernel `1125e00`

Le pilote Ring 3 ne peut pas tourner sous NovaOS sans les changements noyau suivants :

| # | Manque | Proposition |
|---|---|---|
| K1 | `driver_resources::Broker` n’a qu’un backend synthétique. | Backend physique « fenêtres » : projection en Ring 3 des pages Op/Port/Run/Doorbell seulement. La page Cap est lue par le courtier et copiée. Cela exige un amendement explicite du contrat, qui interdit aujourd’hui la remise d’une BAR brute. |
| K2 | `pin_dma` est limité à un cadre de 4 Kio, sans IOVA client. | Allocateur multi-pages par domaine VT-d, avec contrainte d’alignement et de frontière de 64 Kio, IOVA, et révocation et drainage par incarnation. |
| K3 | Les vecteurs MSI/MSI-X sont fixes (`HID_VECTOR 0x54`). | Allocation d’une IRTE et relais NOTIFY (`interrupt/ack` du Broker). |
| K4 | L’accès config `bdf: u8, off < 256` est limité au bus 0. | Suffisant sous Q35 (xHCI sur le bus 0). L’ECAM x86 est requis pour le matériel derrière un pont. |
| K5 | L’arène `IO_BASE` a des emplacements codés en dur. | Allocateur de fenêtres. |
| K6 | Les fonctions `live-logs-6c-qemu` et `input-6d-xhci` détiennent déjà le xHCI en Ring 0. | Exclusion mutuelle à la construction, puis remise au pilote Ring 3 en v0.26.1. |

**Ces six points relèvent de NovaKernel, et éventuellement de NovaSDK pour l’ABI. Ils doivent être coordonnés avec le fil 0.25.1/0.25.2 et soumis à décision MOE. Je ne les commence pas.**

## 5. Lot 1 sans modification du noyau

Le lot 1 comprend le reset, l’initialisation, les anneaux, le No Op et l’énumération d’un périphérique. Il est qualifié sous QEMU standard sans toucher à NovaKernel, en reprenant le modèle du diagnostic L0 (`NovaKernel codex/diag-i219-l0`) :

- **Banc UEFI x86_64** `xhci-banc-l1` dans OS-build. Il lie `xhci-noyau` à une implémentation de `Materiel` en identité physique.
- **Déroulé.**
  1. Localiser le xHCI par ECAM (classe 0C0330).
  2. Allouer des pages `LOADER_DATA`.
  3. Appeler `ExitBootServices` : le firmware cesse alors d’utiliser le contrôleur.
  4. Passer la prise de possession BIOS/OS (capacité Legacy Support).
  5. Exécuter le reset et §3.1 à §3.3 sur le premier port connecté.
  6. Afficher le résultat à l’écran et sur le port série, puis éteindre.
- **Domaine de validité.** Le banc ne prouve que la logique du contrôleur et des automates. Il ne vaut pas preuve d’isolation : pas d’IOMMU, Ring 0 implicite. Le README le dira explicitement.
- **Physique exclu.** Le banc n’est pas destiné au matériel physique : sur le Dynabook, ce serait un essai actif DMA, et A8 est fermé.

Critères de sortie du lot 1 :

1. Reset borné, No Op complété, `USBSTS` sans `HSE` ni `HCE`.
2. Énumération complète (adresse, descripteurs Device et Configuration, `SET_CONFIGURATION`) pour `usb-kbd`, puis pour `usb-storage` (FS et HS selon le port).
3. Tests hôte : TRB, anneaux et cycle, contextes 32/64, automates d’énumération sur un faux contrôleur, injection de `Stall`, de délai dépassé, d’événement hors anneau et de cycle incohérent. Exécution en arm64 et x86_64.
4. Image et EFI reproductibles (`/Brepro`, `/DEBUG:NONE`), avec SHA256SUMS.

## 6. Plan de qualification QEMU

Toute la campagne se déroule sous le verrou QEMU commun (`OS-worktrees/.qualification-utilitaires-exclusive.lock`), avec une copie de magasin OVMF inactif contrôlée avant et après. QEMU 11.1.4 est utilisé avec le firmware `edk2-x86_64-secure-code.fd`, et la sortie série capturée.

| Profil | Machine | Périphériques | Lot |
|---|---|---|---|
| Q1 | q35 | `qemu-xhci` + `usb-kbd` | 1 |
| Q2 | q35 | `qemu-xhci` + `usb-storage` (image brute en lecture seule) | 1 |
| Q3 | q35 | `qemu-xhci,p2=4,p3=4` + `usb-kbd` sur USB2 et `usb-storage` sur USB3 | 1 |
| Q4 | q35 | `qemu-xhci` + `usb-hub` + `usb-kbd` et `usb-storage` derrière le hub | 2 |
| Q5 | q35 | Q4 + `device_add` et `device_del` par QMP pendant les transferts | 2 |
| Q6 | q35 | Q4 sur un hub de deux niveaux | 2 |
| Q7 | q35,iommu | `intel-iommu,intremap=on` + Q5, pilote Ring 3 par le courtier | 3, après K1–K3 |
| Q8 | virt (AArch64) | `qemu-xhci` + Q4 | 3 |

Chaque essai conserve la commande QEMU, la journalisation série, les empreintes de l’image et du magasin, et le verdict au format JSON. Le support `usb-storage` est une copie en lecture seule jusqu’à v0.26.1.

## 7. Lots

| Lot | Contenu | Dépendances |
|---|---|---|
| 1 | `xhci-noyau` : reset, initialisation, anneaux, No Op, énumération d’un périphérique. Tests hôte. Banc UEFI Q1 à Q3. | Aucune modification noyau. |
| 2 | Hubs, branchement à chaud, retrait en vol, Stop Endpoint et Set Dequeue, transferts Bulk et Interrupt génériques. Q4 à Q6 dans le banc. | Lot 1. |
| 3 | `pilote-xhci` Ring 3, `gestionnaire-usb`, IPC, NOTIFY, domaine VT-d. Q7, puis AArch64 Q8. | K1 à K6, décision MOE. |
| 4 | Remise du HID 6D au gestionnaire. Fin de v0.26.0. | Lot 3. |
| v0.26.1 | BOT par `bulk.rs` et `Transport`, puis UAS. Journaux NOVALOGS par `depot.rs` sur la partition FAT32 dédiée. Remise de 6C. | v0.26.0. |

## 8. Reprises et licences

- **Reprises.**
  - De NovaOS `boot/live-6c/` : `bulk.rs` (CBW/CSW), `courtier.rs` (`Transport`, `Refus`), `test_courtier.rs` (modèle de tests). Ces fichiers sont repris par copie vers NovaDrivers, avec leur révision d’origine notée dans l’en-tête.
  - De NovaOS `boot/novalogs/` : `depot.rs`, `disposition.rs` et le format NOVALOGS.
  - La logique de contextes de `tests/input_6d/xhci.py` est reprise comme oracle de test.
- **Code et licences.** Le code est original, sous MIT avec SPDX. Aucune dépendance externe n’est ajoutée à `xhci-noyau`. Le banc UEFI réutilise `r-efi` 6.0.0 (notice déjà présente).
- **Sources primaires.** eXtensible Host Controller Interface for USB, révision 1.2 (Intel, mai 2019), USB 2.0, USB 3.2 (Hub, §10), USB Mass Storage Class BOT 1.0. Elles sont citées par section, sans reproduction.
- **Intégration.** L’intégration dans l’assemblage (`components/novadrivers.lock.json`) exige un verrou successeur et une décision MOE.
