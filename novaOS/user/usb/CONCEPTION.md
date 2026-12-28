# Pile USB xHCI v0.26.0 · conception

État au 25 décembre 2026 : lots 1 et 2 écrits et essayés sous QEMU ([qualification](../../tests/xhci-banc/QUALIFICATION.md)). Le lot 3, pilote hors du noyau, reste à faire. Aucun matériel physique n’est concerné. Les sections 1 à 8 datent du 18 décembre. La section 9 les complète et prime sur elles.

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

## 9. Mise à jour du 25 décembre 2026

### 9.1 Admission des appareils

Règles demandées par Théo, écrites dans `libs/xhci/src/politique.rs` et appliquées par `pile.rs` :

1. **Refus par défaut.** Seuls les hubs et les claviers Boot sont reconnus en v0.26.0. Un appareil refusé n’est jamais configuré.
2. **Nouveau clavier bloqué.** Il est adressé, pas configuré, donc muet. Un clavier déjà autorisé doit l’accepter.
3. **Premier clavier.** Sans clavier interne ni clavier autorisé, NovaOS affiche un code de six chiffres tiré au hasard, à recopier sur le nouveau clavier. Un appareil malveillant ne voit pas l’écran. Trois essais. Rien de ce qui est tapé pendant l’épreuve n’atteint la session.
4. **Session verrouillée.** Aucun nouvel appareil n’est adressé. Les demandes en attente tombent. Au déverrouillage, les ports occupés sont réexaminés sous les mêmes règles.
5. **Aucune mémoire.** Un clavier débranché redevient inconnu, car VID et PID se falsifient.

Conséquence de la règle 4 : sur un PC sans clavier interne, un clavier rebranché pendant le verrouillage ne permet plus d’ouvrir la session. L’option la plus stricte est retenue.

Un appareil qui contient un clavier est jugé comme un clavier. Son autre fonction n’est pas ouverte. Un hub composite est refusé. Une incohérence dans les descripteurs fait refuser l’appareil entier.

### 9.2 Mémoire et retrait

- Chaque endpoint a un seul transfert en vol, dans son propre tampon de 4 Kio.
- La mémoire d’un slot n’est réutilisée qu’après la complétion de Disable Slot. Sinon elle est condamnée.
- Un appareil est désigné par son slot et une date. Une ancienne désignation ne peut pas atteindre son successeur.

### 9.3 Besoins du noyau, revus sur NovaKernel `459faff` (0.25.3)

| # | État | Suite pour le lot 3 |
|---|---|---|
| K1 | Ouvert | Garder l’interdiction de remettre une BAR brute. Le noyau exécute lui-même chaque accès du pilote, registre par registre, sur une liste fermée. DCBAAP, CRCR, ERSTBA et ERDP ne reçoivent que des adresses qu’il a accordées. Aucun amendement du contrat. |
| K2 | Fourni en grande partie | `garde_dma::permanente::Titre` donne un domaine VT-d par carte, page par page, avec retrait confirmé. Il reste à demander des suites de pages contiguës, ou à réduire chaque structure à une page. |
| K3 | Fourni en grande partie | `Titre::router` et `derouter` donnent une interruption remappée. Il reste le relais vers le pilote. |
| K4 | Fourni | Le chemin jusqu’à la carte est ouvert pont par pont. |
| K5 | Ouvert | Fenêtre du BAR réservée au noyau. |
| K6 | Ouvert | Le journal sur clé (`journal_usb`) et le clavier 6D prennent aussi le contrôleur : exclusion à la construction. |

Le contexte d’entrée et les anneaux contiennent des adresses que le noyau ne relit pas. Le domaine VT-d borne ce que le contrôleur peut atteindre : les seules pages du pilote.

## 10. Lot 3 réalisé : le pilote hors du noyau

Trois pièces, dans le noyau ordinaire x86_64 de NovaKernel (`cfg(pile_usb)`), absentes des autres :

- `pilote.rs`, processus Ring 3 sans autre droit, qui contient toute la pile (`libs/xhci`) ;
- `hardware/usb/mediation.rs` dans NovaKernel, liste fermée des registres, sans dépendance, testée sur l’hôte ;
- `hardware/usb/mod.rs` et `sched/process/pilote_usb.rs`, prise du contrôleur, pages, interruption, surveillance et relance.

Le pilote parle au noyau par l’appel `PORTAL` existant (`fil.rs`), reconnu par le numéro du processus et une clé tirée à chaque lancement. Aucun numéro d’appel nouveau, aucun changement du SDK.

| Menace | Réponse | Essai |
|---|---|---|
| Adresse non accordée dans un registre | Refus, bus coupé, pilote arrêté | h1 |
| Registre hors liste, en lecture ou écriture | Idem | h2, h3 |
| Adresse interdite cachée dans un anneau | VT-d bloque la carte, pilote arrêté | h4 |
| Pilote muet plus de 5 s | Arrêt | h5 |
| Plantage du pilote | Contrôleur remis à zéro, pilote neuf | h6 |
| Demande de mémoire au-delà de 512 pages | Refus, pilote arrêté | h7 |
| Page partagée passée comme tampon d’un appel | Refus de l’appel | h8 |
| Frappes au nom d’un clavier non admis | Jetées par le noyau | h9 |
| Chutes répétées | Trois relances, puis abandon | h10 |

Un pilote relancé ne garde aucun accord : tout clavier redevient inconnu.

Décisions : seuls les contrôleurs du bus 0 sont pris (rien n’est lu derrière un pont) ; l’espacement des interruptions (IMOD) appartient au noyau ; MSI seulement, sinon le pilote scrute toutes les 50 ms.

## 11. Lot 4 réalisé : claviers USB de la console

**Le noyau décide, pas le pilote.** `hardware/usb/admission.rs` tient l’état de chaque clavier et compile le même `epreuve.rs` que la bibliothèque. Le code naît dans le noyau, n’est affiché que sur une ligne réservée de l’écran et ne passe jamais par le pilote. Les frappes d’un clavier que le noyau n’a pas admis sont jetées, même si le pilote les envoie (essai h9).

| Situation | Réponse |
|---|---|
| Aucun clavier n’a encore servi | Un même code à six chiffres pour tous les claviers bloqués ; celui qui le recopie est admis |
| Trois codes faux, tous claviers confondus | Clavier écarté et code neuf, après une attente doublée à chaque fois, de 1 à 64 s |
| Un clavier est déjà autorisé | Une question à la fois, avec le port ; `Ctrl+O` accepte, `Ctrl+N` refuse, depuis ce clavier |
| Ajouts interdits (`Ctrl+L`) | Rien de nouveau n’est lu ; les claviers admis continuent |
| Appareil autre que clavier ou hub | Refus |

Le clavier interne n’est autorisé qu’à partir de sa première frappe : une puce i8042 sans clavier ne bloque donc personne. Les contrôleurs USB sont pris avant lui, pour que le firmware cesse d’imiter un clavier interne avec un clavier USB.

Chaque décision porte la date de la demande : un appareil échangé entre la question et la réponse n’en profite pas.

Une réponse ne compte qu’une seconde après l’affichage de sa question : une frappe destinée à la précédente ne décide pas de la suivante.

L’écran affiche le nombre de chiffres reçus. Le journal donne le modèle annoncé, la première lecture et chaque lecture manquée, jamais une touche ni le code. Le modèle annoncé ne donne aucun droit : un appareil annonce ce qu’il veut.

Limites :

- un clavier accepté peut taper ce qu’il veut, comme tout clavier ;
- un pilote pris en main peut taper à la place d’un clavier déjà admis ;
- un contrôleur que le firmware refuse de rendre garde son imitation de clavier interne ;
- pas de répétition d’une touche maintenue, ni de voyants ;
- `Ctrl+L` n’est pas encore relié à un verrouillage de session, qui n’existe pas dans la console actuelle ;
- les ports partagés avec un ancien contrôleur Intel (EHCI) sont basculés vers le xHCI, ce que QEMU ne sait pas essayer.

## 12. Essais sur PC

Première image, 26 décembre 2026, Dynabook et MSI : contrôleur pris, clavier USB accepté, texte saisi, webcam et lecteur de carte refusés. Validés par Théo.

Deuxième image, même jour, MSI : code accepté sur le même port 8, texte saisi, aucune lecture manquée.

Point ouvert : lors du premier essai du MSI, le code recopié sur ce port n’avait pas été pris. Le défaut ne s’est pas reproduit et sa cause reste inconnue. En cas de retour, relever à l’écran le nombre de chiffres reçus et les lectures manquées (§11).

## 13. Version 0.26.1 : clés et disques

### 13.1 Usage

Un seul usage : écrire le journal du démarrage dans la partition NOVALOGS de la clé qui a démarré le PC. Aucun autre fichier n’est lu ni montré, aucun système de fichiers n’est monté.

1. Une clé ou un disque branché reste bloqué. L’écran pose la question avec le port.
2. Exception, depuis la 0.26.9 : un support présent au démarrage, et sans aucun autre, est ouvert sans accord une seule fois. Il ne sert que si son identité est celle du disque de démarrage, et ne reçoit pas le journal. Depuis la 0.26.10, plusieurs supports présents au démarrage sont vérifiés un à un (`O_RECONNAITRE`), sans rien remettre au noyau. Le seul qui porte cette identité est ouvert (`O_OUVRIR`) ; si deux la portent, l’utilisateur choisit.
3. `Ctrl+O`, depuis un clavier autorisé, vaut **un** dépôt. Il n’y a pas de code pour une clé : sans clavier autorisé, elle reste fermée.
4. Le pilote ouvre le support, contrôle son identité, écrit, vide le cache, relit, puis referme. Un nouveau dépôt demande un nouveau branchement et un nouvel accord.
5. Depuis la 0.26.10, un administrateur peut bloquer les ports. Le noyau n’admet plus alors que les claviers présents au démarrage, une clé de sécurité, et un support qui porte l’identité du disque de démarrage quand la clé des comptes manque.

L’image de la clé vient de `boot/novalogs/cle.py` (NovaOS) : table GPT, partition de démarrage et partition FAT32 NOVALOGS au format 6C, huit emplacements BOOT0001 à BOOT0008 de fichiers préalloués.

### 13.2 Code

| Fichier | Rôle |
|---|---|
| `libs/xhci/src/stockage/bot.rs` | Transport BOT : une commande, ses données, son état |
| `libs/xhci/src/stockage/uas.rs` | Transport UAS : sans flux en USB 2, avec le flux 1 en USB 3 |
| `libs/xhci/src/stockage/scsi.rs` | Identification, capacité, lecture, écriture, vidage |
| `libs/xhci/src/stockage/novalogs.rs` | Lecture stricte de la GPT, de la FAT32 et des emplacements |
| `libs/xhci/src/stockage/depot.rs` | Seule fonction qui écrit |
| `user/usb/support.rs` | Lien avec les tuyaux USB, délais, bilan au noyau |
| `hardware/usb/admission.rs`, `journal.rs` (NovaKernel) | Accord, journal gardé en mémoire |

Un appareil qui propose BOT et UAS est ouvert en UAS. Une seule commande est en vol, avec une étiquette neuve à chaque fois.

### 13.3 Défense

| Menace | Réponse | Essai |
|---|---|---|
| Écriture sur un autre disque | L’identité GPT doit être celle du disque de démarrage, donnée par le chargeur | s4 |
| Écriture hors de NOVALOGS | Secteurs relus dans la FAT, contrôlés contre les bornes de la partition | toutes les images comparées secteur par secteur |
| Effacement d’un ancien journal | Seul un emplacement entièrement vierge est écrit | s5 |
| Capacité mensongère, taille ou état faux, réponse courte ou trop longue | Appareil abandonné, sans nouvel essai | m1 à m3, u2 |
| Contenu qui change entre deux lectures | Tout est relu avant le sceau et la table est contrôlée à nouveau | m2 |
| Clé qui est aussi un clavier | Refus de l’appareil entier | m4 |
| Appareil muet ou très lent | Délai de 10 s par transfert, 180 s par dépôt ; les claviers restent servis | m5 |
| Retrait pendant l’écriture | Emplacement incomplet, sans sceau ; aucune écriture rejouée | s6, u1 |
| Pilote qui demande le journal sans accord | Refus, pilote arrêté | h11 |

### 13.4 Limites

- **Un pilote pris en main commande sa propre carte.** Il pourrait écrire ailleurs sur une clé branchée. Le noyau borne sa mémoire et lui refuse le journal, mais ne contrôle pas les secteurs.
- L’accord porte sur un port, pas sur une clé reconnue : l’écran ne montre pas de nom, qu’un appareil pourrait inventer.
- L’identité GPT distingue les clés mais n’est pas un secret. Une copie exacte de la clé de démarrage passe pour elle.
- Le journal est limité à 64 Kio ; la suite est coupée. Il contient des adresses de cartes et n’est pas chiffré.
- Secteurs de 512 octets seulement. Un appareil composite est refusé.
- Les huit emplacements pris, il faut réécrire l’image de la clé.

### 13.5 Essai sur PC

26 décembre 2026, une même clé de 8 Go sur le MSI puis le Dynabook, en BOT : journal déposé dans BOOT0001 puis BOOT0002, relu sous macOS, empreintes justes, six autres emplacements vierges. Cette clé refuse `SYNCHRONIZE CACHE` : l’écran l’annonce et le bilan porte `vidage=0`. UAS et retrait pendant l’écriture n’ont pas été essayés sur PC.
