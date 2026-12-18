# Banc xHCI L1 — lot 1 de la pile USB v0.26.0

**Statut : qualification de laboratoire QEMU uniquement.** Ce n'est ni une admission ordinaire ni un essai physique. Le banc refuse tout contrôleur autre que `qemu-xhci` (1b36:000d). A8 physique reste fermé.

## Périmètre du lot 1

Le cœur `novaOS/libs/xhci` (`xhci-noyau`) est une bibliothèque `no_std`, sans dépendance, placée derrière le trait `Materiel`. Il couvre :

- la prise de possession BIOS/OS (Legacy Support), l'arrêt puis le reset (HCRST, CNR) ;
- DCBAA, scratchpads, anneau de commandes et anneau d'événements (ERST, une entrée) ;
- les No Op, y compris le passage du Link TRB et le basculement du cycle ;
- le reset des ports USB 2 et l'attente PED en USB 3 ;
- Enable Slot, Address Device, Evaluate Context (MPS0), lecture des descripteurs Device et Configuration, Configure Endpoint, SET_CONFIGURATION ;
- la reprise après un STALL (Reset Endpoint, Set TR Dequeue) et après un délai dépassé (Stop Endpoint) ;
- le comptage des événements hors anneau, orphelins ou inconnus, au lieu de les suivre.

Le banc UEFI `novaOS/tests/xhci-banc-l1` procède ainsi :

1. Il repère le xHCI par ECAM et réserve 2 Mio sous 4 Gio.
2. Il appelle ExitBootServices, puis reprend le contrôleur en identité physique.
3. Il publie 300 No Op et énumère chaque port connecté.
4. Il écrit les lignes `NVXHCI1` sur COM1 et à l'écran, puis éteint la machine.

Le lot 1 n'apporte aucun changement à NovaKernel. Le pilote Ring 3 (lot 3) dépend des écarts noyau K1 à K6 décrits dans `novaOS/user/usb/CONCEPTION.md`.

## Construction (hors ligne, reproductible)

```
cd novaOS/libs/xhci && cargo test --offline          # 21 tests hôte (faux contrôleur)
cd novaOS/tests/xhci-banc-l1
RUSTC=$(rustup which --toolchain stable rustc) cargo build --offline --release --target x86_64-unknown-uefi
python3 construire_image.py <xhci-banc-l1.efi> <image neuve>
python3 -B outils/qualifier.py <image> <sortie neuve>
```

| Élément | Valeur |
|---|---|
| rustc | 1.100.1 (20ddd0171 2026-11-25) |
| `xhci-banc-l1.efi` | `1345d18baac7ff97b28897582ecfba6c483b5fe0595e982507240d0fb7e63bd7` (51 200 octets, identique après reconstruction propre) |
| image GPT/FAT32 64 Mio | `7380e093ffd75bb3c7eabe0ed9265714f1b8083e1e6156fd91bcac4ac5bbaef8` |
| QEMU | 11.1.4, TCG, q35, OVMF secure 5M (`edk2-x86_64-secure-code.fd` 32807682…) |

## Résultats (18/12/2026, Intel i9-9880H, verrou QEMU commun)

| Profil | Périphériques | Résultat |
|---|---|---|
| Q1 `q1-cle` | clé de démarrage | OK : SS 5G, slot 1, MPS0 512, 08/06/50, état slot Configured |
| Q2 `q2-hid` | clé, clavier, tablette | OK : SS + 2 × HS 480M, 3 slots, 03/01/01 et 03/00/00 |
| Q3 `q3-deux-cles` | deux clés | OK : 2 × SS, slots 1 et 2 |

Toutes les configurations donnent : No Op 300/300, `hors_anneau=0 orphelins=0 inconnus=0`, `USBSTS` sans HSE ni HCE, arrêt propre et `verdict=OK`.

Dans chaque configuration, la copie unique du magasin inactif garde PK, KEK, db et dbx intacts, et les écarts restent dans les variables admises. La clé reste intacte et les originaux OVMF sont inchangés.

Les relevés sont dans `qualification/` : `resultat.json` et les lignes `NVXHCI1` de chaque profil.

## Constats

- `qemu-xhci` présente le protocole USB 3 sur les ports 1 à 4 et USB 2 sur les ports 5 à 8. `usb-storage` s'attache en SuperSpeed. Avec ce contrôleur, `usb-kbd` et `usb-tablet` s'annoncent en high speed.
- Le firmware rend le contrôleur à l'arrêt après ExitBootServices (`en_marche=0`). Aucune Legacy Support n'est annoncée.

## Restes (lots suivants)

- Q4 à Q8 : concentrateur, débranchement et rebranchement, IOMMU, MSI, contrôleurs réels.
- Classes HID et stockage (BOT/UAS).
- Intégration Ring 3 après les écarts noyau K1 à K6.
- Énumération full/low speed réelle : non couverte par qemu-xhci. Elle n'est testée que sur le faux contrôleur hôte.
