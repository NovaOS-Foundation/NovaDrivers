# Pilote xHCI hors du noyau · qualification QEMU des lots 3 et 4

26 décembre 2026. QEMU q35 en émulation, `intel-iommu` avec remappage des interruptions, 2 processeurs, noyau `pile-usb-hostile`, scénario `usb-pile-test`. Essais sur PC : voir `user/usb/CONCEPTION.md`, §12.

18 scénarios réussis sur 18 (`qualifier.py`) : 8 de fonctionnement (code du premier clavier, accord, codes faux, deux claviers à la fois, appareils inconnus, hubs, 30 retraits, verrou, interruption MSI) et 10 d’attaque (voir `user/usb/CONCEPTION.md`, §10 et §11).

Chaque scénario finit par un bilan sans événement hors anneau ni slot perdu, un contrôleur rendu sans refus de VT-d, et la mémoire rendue. La mesure part après un premier cycle complet : le noyau garde ensuite ses tables. L’épuisement volontaire (h7) fait garder 2 pages de tables de plus, sans croissance sur trois répétitions.

`qemu-xhci` n’offre que MSI-X : le pilote y scrute. L’interruption est essayée avec `nec-usb-xhci`.

Non essayable ici : vrai contrôleur, hub rapide, firmware qui garde la main sur l’USB, appareil malveillant réel.

La console ordinaire a aussi été essayée, avec puis sans clavier interne : code, `Ctrl+O`, `Ctrl+L`, accents, refus d’une clé USB. Contrôle visuel de captures d’écran, non automatisé.
