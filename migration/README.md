# NovaDrivers v0.25.0 · Extraction 05A

[English](README.en.md) · [Reproduction](replay.md) · [Carte des sources](inventory.json) · [Consultation des documents d’origine](sources.md)

**Décision proposée à la MOE.** Accepter la projection des sources et préparer séparément le raccordement. Les deux noyaux et les témoins comparés sont identiques. La compilation complète demande encore l’assemblage NovaOS. Aucun pilote supplémentaire n’est admis sur une machine.

## Périmètre et autorité

La [liste exacte](scope.json) comprend 165 chemins propres et la notice MIT `novaOS/LICENSE`. Seuls les 165 chemins sont réimportés. La notice reste commune et son identité est contrôlée. Les chemins et modes Git sont conservés. Une première liste de 163 entrées a été complétée avant la projection définitive par le générateur PCI, le constructeur du paquet E2400 et son contrôle hôte. Leur fonction est propre à ces pilotes. Leurs entrées externes restent chez leurs producteurs.

| Sous `novaOS/` | Responsabilité | Consommateurs et limites |
|---|---|---|
| `libs/catalogue-pilotes`, `libs/gestionnaire-pilotes` | Analyse, sélection, gestionnaire simulé, tests, vecteurs publics et six documents | Hors UEFI le catalogue utilise `user/novaauth` avec `distribution-lab`, qui dépend de NovaFS. Le test `cycle.rs` lit `docs/gestionnaire-pilotes/cycle-et-ipc.md` chez NovaOS. Les résultats historiques de qualification restent chez NovaOS. |
| `user/devices.rs`, `device_*`, `edu*`, `nvme_{driver,manager,ipc,protocol,diagnostic}.rs` | Gestion, acteurs et protocoles privés EDU et NVMe | Le service bloc, `nvme_block`, `nvme_rw_block` et `nvme_client` restent chez NovaOS. Le test du diagnostic appartient au pilote. Le test du contrôleur privilégié reste système. |
| `user/virtio_net`, `net_preparation.rs`, `ethernet/adaptateur.rs`, `gestionnaire-4d` | Pilote VirtIO réseau, adaptateur détenteur du bail, gestionnaire et paire de laboratoire | `backend.rs`, `canal.rs`, les messages partagés, les services et protocoles restent chez NovaOS en attendant NovaNet. Le transport bloc privilégié reste NovaKernel. |
| `user/ethernet-pci`, `user/killer-e2400`, tests propres | ALX B0, Intel TGP, 82574L, tables, modèles, descripteurs et paquet de laboratoire | Les témoins utilisent `tests/ethernet_v1/lib.rs`. Les modèles PCI lisent aussi le courtier simulé et des sources NovaKernel. Les recettes mêlant image, réseau et VM restent chez NovaOS. |
| `user/input/{driver,hid,set2}.rs` | Acteur clavier, décodage HID et Set 2 | Focus, composition, session et banc mixte `input_6d` restent chez NovaOS. Aucun transfert de contrôleur USB. |

### Graphe des dépendances

Les flèches vont du consommateur à son fournisseur. Les arêtes de test et de construction conditionnelle ne donnent aucun droit à l’exécution.

```text
NovaOS (assemblage) -> NovaKernel + NovaSDK + NovaFS + NovaCoreUtils + NovaDrivers
NovaKernel (inclusions Rust) -> NovaDrivers (contrats internes et décodage)
NovaDrivers (acteurs) -> NovaSDK (ABI, appels, runtime) + sources de service NovaOS
gestionnaire-4d -> gestionnaire-pilotes -> catalogue-pilotes
catalogue hors UEFI -> novaos-identity / distribution-lab -> NovaFS
5W UEFI -> catalogue-pilotes + vecteurs publics
tests E2400 -> ethernet_v1 + gestionnaire simulé + identité de laboratoire
tests PCI -> port_oem et suivi_irq de NovaKernel
```

Les huit inclusions directes par NovaKernel portent sur sept sources. `discovery.rs` lit `device_inventory.rs`. Les processus EDU, VT-d et NVMe lisent `edu_protocol.rs`, `edu_dma_protocol.rs` et `nvme_protocol.rs`. Le chemin de saisie lit `hid.rs` et la reprise dynamique lit `reprise_wire.rs`. `port_oem.rs` et `mac_passif.rs` partagent `lecture_bornee.rs`, qui lit aussi la sélection et les identifiants. Plusieurs chemins sont conditionnels. Le noyau conserve les accès privilégiés, le courtier, les contrôles de capacités et les révocations. NovaSDK reste propriétaire de `abi/input.rs`, `abi/files.rs`, `user/storage/runtime.rs` et des autres contrats publics. À l’exécution, les acteurs ne reçoivent que les canaux, copies et droits déjà prévus par leur profil.

Il existe des lectures dans les deux sens entre les arbres Kernel et Drivers. Le constructeur système assemble les chemins avant compilation, produit les programmes utilisateur puis les incorpore. Le test PCI réutilise des modules du noyau. Aucun paquet ne doit demander la construction préalable du noyau final pour fournir ses propres sources. Les verrous de l’intégrateur permettent de conserver cet ordre sans cycle de versions.

La [matrice](evidence/consumers.json) distingue les entrées signalées par le compilateur des 256 références textuelles candidates. Elle couvre les 166 chemins. 124 apparaissent dans au moins un relevé de dépendances, y compris les quatre tests directs par ISA dont les dépendances ont été demandées séparément. Les lecteurs conditionnels, fichiers générés, scripts et renvois documentaires exigent également une revue. Une case vide ne justifie aucun retrait. Les cinq pistes critiques pour le futur raccord sont les inclusions du noyau, 5W, les recettes Cargo directes, les programmes produits par `build.rs` et les bancs qui relisent Git.

## Conservation et provenance

La [base NovaOS](https://github.com/NaviStorm/NovaOS/tree/53b4f40a147224782073e83781da569dac354ca0) fournit les anciens SHA. La [projection](https://github.com/NovaOS-Foundation/NovaDrivers/tree/bc05043d405fddbaa903f1c9953d6d6a72fa7082) a pour arbre `bb50ec15ba53067a05f7385baff3d85a7a775966`. Le [verrou de preuve](source.lock.json) fixe les quatre composants, les dépendances, les empreintes des index et l’entrée système. Il sert exclusivement à reproduire cette comparaison.

La [carte historique](history.json) traite les 634 révisions accessibles depuis la base. Neuf précèdent le premier contenu retenu, 570 n’ajoutent aucun état ni parent distinct et 55 donnent un commit projeté. Le préfixe antérieur au regroupement sous `novaOS/` est normalisé. Arbres, modes, parents utiles, auteurs, commetteurs, dates, encodages et messages ont été contrôlés. Les signatures des commits d’origine restent vérifiables sur leurs objets d’origine. La projection rejouée depuis NovaOS et celle issue de la restauration ont la même carte et la même pointe. Onze révisions supplémentaires touchent ces chemins en dehors de cette ascendance. Elles restent dans l’historique sauvegardé.

Le [relevé de restauration](evidence/recovery.json) concerne le SSD indépendant. La chaîne chiffrée antérieure a été restaurée puis complétée de 183 objets. Les 122 références, 1 122 commits dont 86 privés, 27 652 objets et dix états locaux ont été contrôlés en isolation. `git fsck --full --strict` réussit. Les références automatiques de session et les caches ignorés sont hors inventaire. Aucun travail privé n’a été ajouté à la projection. Le dépôt de destination reste privé avec une seule branche permanente. La sauvegarde de livraison est contrôlée séparément après le commit final.

La [licence MIT](../novaOS/LICENSE) est conservée. Le [relevé des dépendances](evidence/provenance.json) couvre les 70 archives de registre distinctes des quatre verrous Cargo propres, avec empreintes des notices trouvées. Ce relevé inclut des dépendances conditionnelles. Conserver les licences applicables, notamment BSD et Unicode, lors d’une distribution. `r-efi` ne fournit pas de fichier séparé sous les noms de notice recherchés. Vérifier ses termes si distribué. NovaFS reste MPL-2.0. Aucun code Linux importé. Le générateur des identifiants PCI a vérifié les deux sorties depuis la révision Linux verrouillée. Les graines répétées, signatures et clés publiques des vecteurs sont exclusivement destinées aux modèles.

## Qualification différentielle

Les [résultats détaillés](evidence/comparison.json) comparent deux constructions neuves au même chemin, avec les mêmes outils et options. L’export de référence utilise les quatre verrous NovaOS. L’autre export exclut dès le départ les 165 chemins et les matérialise exclusivement depuis les objets Git NovaDrivers. L’ensemble de 8 094 entrées contrôlées, hors reçus JSON et sorties de construction, a la même empreinte `4a9e7d2c7474e9a8038a3de64124ceeca2aacf1e8692599f016c62b72691455f`. Les deux reçus sont publiés après vérification. La copie de reçu historique dans `migration/` sert à vérifier sa sérialisation exacte. Elle ne remplace aucun objet.

| Comparaisons binaires identiques | AArch64 | x86_64 |
|---|---:|---:|
| Produits ordinaires dont noyau | 55 | 57 |
| Témoins nus, y compris `devices.bin` déjà compté | 3 | 12 |
| Bibliothèques et témoins des modèles | 8 | 8 |
| Exécutables des tests Cargo Darwin | 16 | 16 |
| [Gestionnaire et paire 4D](evidence/manager.json) | 2 | 2 |
| Total des comparaisons | 84 | 95 |

Ces 179 comparaisons représentent 173 empreintes distinctes. Les 112 produits ordinaires correspondent également à 04C. Les fichiers de dépendances des noyaux seuls omettent les appels séparés à rustc du constructeur. Les [témoins](../tools/witness.py) et [relevés directs](evidence/host-inputs.json) complètent cette mesure. `devices.bin` a été comparé au produit ordinaire. Les acteurs 4D utilisent les options par défaut de leur paquet et les signatures temporaires des graines publiques sur le témoin VirtIO. Sur x86_64 ce contrôle ne reproduit pas la variante de reprise 4F. Aucun acteur nu n’a été lancé. Le PE standard 5W consomme directement 15 chemins projetés. Sa reconstruction donne le même SHA-256 et les mêmes entrées que 04C. Les cinq autres témoins auxiliaires 5U/5I ne justifiaient pas une nouvelle compilation.

Sur chaque arbre et chaque ISA Darwin, 152 tests CPU réussissent. Détail par suite dans le relevé, dont 26 catalogue, 33 gestionnaire, 44 E2400, 27 PCI, 12 entrée, 8 VirtIO et 2 NVMe. Une mesure de performance du catalogue est ignorée comme prévu. ARM64 est natif et x86_64 passe par Rosetta. Le [registre](evidence/registry.txt) confirme neuf tests ABI, 48 sélecteurs, les clients C/C++ et cinq tests des fiches. Les [25 cas de provenance](evidence/negative.json) comprennent trois acceptations et 22 refus. Aucun refus n’a atteint le témoin Make. Les constructions réelles avec `make -j8` sont contrôlées séparément. Le test d’objet absent retire réellement le blob du dépôt jetable.

### Écarts et limites

- Sur la référence, une première commande hors profil a omis les options logicielles de cryptographie des deux bibliothèques. La compilation x86_64 de `poly1305` s’est arrêtée par SIGTRAP. Le profil documenté passe des deux côtés. La cause interne du signal reste inconnue.
- Le premier témoin VirtIO utilisait par erreur `demo.ld` et dépassait sa limite. Le constructeur sélectionne `novafs/service.ld` pour ce port. La comparaison emploie ce choix, sans changer la borne. Pour 4D, le rustc Homebrew par défaut ne trouvait pas `core` sur cible nue. La recette fixe explicitement le rustc stable déjà installé.
- Le [contrôle de préfixe](evidence/prefix.json) reproduit les deux empreintes E2400 en changeant uniquement le préfixe Rust. Le préfixe historique reproduit exactement l’ELF du paquet. Aucune signature historique n’a été régénérée. Les résultats ne garantissent pas la reproductibilité à chemin arbitraire.
- Les profils de laboratoire, leurs bornes de versions (dont `os_before=[0,21,0]` dans les descripteurs concernés), les limites antérieures du SDK et les deux ELF historiques 0.2.0 non reproduits restent inchangés. Le profil de contrôle utilise Apple Clang. Les réserves libc++ Homebrew et rustfmt 5U restent ouvertes. Pas de nouvelle exécution 5U intégrale, de tests de panne, de QEMU, de démarrage matériel ni d’installation. Aucun droit DMA ou IRQ nouveau. A8 fermé, gel `33bfa7c6` et portages suspendus maintenus.

## Raccordement proposé, soumis à revue

1. Dans une branche NovaOS ultérieure, verrouiller le commit **de livraison** vérifié, son arbre et la projection. Importer les 165 chemins, contrôler séparément la notice partagée et refuser tout recouvrement. Le présent outil de preuve fixe une ancienne base système et ne doit pas devenir une dépendance de production.
2. Exiger un dépôt local, l’export par objets, un reçu après contrôle complet et une vérification avant Make parallèle, Cargo, rustc, 5W, les lecteurs directs et le registre à index privé. Préserver les chemins de `kernel/build.rs` et les entrées externes. Un appel brut depuis le dépôt incomplet devra être redirigé ou refusé.
3. Requalifier les seules différences. Décider séparément de l’intégration et du retrait après contrôle nominatif des consommateurs, des pièces historiques, des liens et de la restauration. Les textes extraits restent consultables avec leur contexte d’origine. Les anciennes recettes qui interrogent Git s’exécutent à leur révision documentée.

**Retour arrière actuel.** Continuer à assembler NovaOS à la base indiquée avec ses quatre verrous. Aucun basculement n’a eu lieu. Conserver la livraison et ses preuves. Restaurer au besoin le bundle vérifié dans un répertoire neuf et contrôler son SHA, son arbre, `fsck` et le manifeste. Aucune réécriture de branche.
