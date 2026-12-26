# Banc xHCI — pile USB v0.26.0

**Statut : laboratoire QEMU seulement.** Ni admission ordinaire, ni essai physique. Le banc refuse tout contrôleur autre que `qemu-xhci` (1b36:000d). Il tourne en Ring 0, sans IOMMU : il ne prouve rien sur l'isolation du pilote ni sur la mémoire. A8 physique reste fermé.

- Lot 1 (18 décembre 2026) : [dossier](qualification/lot1/QUALIFICATION.md). Le banc s'appelait alors `xhci-banc-l1`. Ses vérifications sont rejouées à chaque démarrage.
- Lot 2 (25 décembre 2026) : ci-dessous.

## Rejouer

```
cd novaOS/libs/xhci && cargo test --offline
cd novaOS/tests/xhci-banc && cargo build --offline --release --target x86_64-unknown-uefi
python3 construire_image.py <xhci-banc.efi> <image neuve>
python3 outils/qualifier.py --image <image> --code <OVMF_CODE> --vars <OVMF_VARS> --sortie <dossier neuf>
```

Sur le Mac du projet, ajouter `--verrou` avec le verrou QEMU commun.

## Lot 2 · 25 décembre 2026

QEMU 8.2.2 (Ubuntu, x86_64, TCG), OVMF 4M sans Secure Boot, rustc 1.100.1. L'image et les firmwares sont désignés par leur SHA-256 dans [resultat.json](qualification/lot2/resultat.json). Ce n'est ni le QEMU 11.1.4 ni le firmware sécurisé du lot 1.

| Scénario | Ce qui est exercé | Résultat |
|---|---|---|
| `q0-lot1` | Lot 1, puis nouvelle incarnation du pilote et lecture continue de la clé | OK |
| `q1-claviers` | Code du premier clavier, accord pour le second, droits perdus après retrait | OK |
| `q2-code-faux` | Trois codes faux : clavier écarté jusqu'à son prochain branchement | OK |
| `q3-inconnus` | Tablette, souris, audio, réseau et lecteur de carte refusés | OK |
| `q4-hubs` | Deux hubs en cascade, transferts derrière eux, retrait de la branche en plein transfert | OK |
| `q5-vagues` | Vingt retraits pendant des lectures | OK |
| `q6-verrou` | Session verrouillée : rien de nouveau, le clavier admis reste utilisable | OK |

Partout : aucun événement hors anneau, orphelin ou inconnu, aucun slot condamné, clé inchangée.

Sur le faux contrôleur, 51 tests passent. 30 portent sur le lot 2, dont les appareils malveillants : descripteurs piégés, configuration qui change entre deux lectures, clé cachant un clavier, hub composite, longueurs mensongères, 400 branchements de suite.

## Non couvert

- **Hub High Speed ou SuperSpeed et TT.** Le hub de QEMU est Full Speed. Ces cas ne tournent que sur le faux contrôleur.
- **Appareils malveillants réels.** QEMU ne sait pas en présenter. Ils ne sont simulés que sur le faux contrôleur.
- **Contrôleur physique**, Legacy Support, scratchpads, surintensité réelle.
- **Interruptions.** Tout fonctionne par scrutation.
- **Isolation.** Pilote hors du noyau et domaine VT-d : lot 3.
