# Fuzzing de la pile USB

Le pilote USB (`user/usb`, `libs/xhci`) et la partie USB du noyau (`hardware/usb` de NovaKernel)
sont compilés tels quels pour la machine de développement, puis branchés à un contrôleur xHCI
simulé. libFuzzer choisit les appareils, leurs réponses, les retraits et les gestes de
l'utilisateur. Le temps est simulé : une minute d'USB dure quelques centièmes de seconde.

| Cible | Ce qui ment |
| --- | --- |
| `pilote` | les appareils : descripteurs, réponses, silences, retraits |
| `controleur` | le contrôleur : registres et événements |
| `noyau` | le pilote lui-même, qui envoie n'importe quelle demande au noyau |
| `descripteurs`, `stockage` | les lecteurs de descripteurs et de stockage, seuls |

Est un défaut : une panique ; pour `pilote`, aussi un pilote arrêté par le noyau, un accès mémoire
hors de ses droits, une frappe reçue sans accord, une écriture annoncée réussie mais absente du
support, un appareil honnête privé de service sans cause.

    construire.py --drivers NovaDrivers --noyau NovaKernel --sdk NovaSDK BANC
    campagne.py BANC DOSSIER --end 2027-01-02T15:00 --jobs 12
    BANC/programmes/rejouer --cible pilote FICHIER

`BANC` et `DOSSIER` sont hors des dépôts. La campagne part des entrées de `entrees/`, qui
rejouent les cas difficiles déjà rencontrés, et de `graines.py`. `etat.json` donne l'état à la
minute, `defauts/` garde les entrées fautives. Un arrêt propre se demande par SIGTERM.

Limites : ni le matériel réel, ni la table IOMMU, ni la concurrence entre cœurs ne sont simulés.
