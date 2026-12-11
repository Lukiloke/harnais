# Roadmap de features — harnais (Rust)

Document de référence pour la suite du projet. Il part de
[l'issue #1](https://github.com/Lukiloke/harnais/issues/1) et de l'état réel du
code Rust dans `rust-port/`, au commit `0d64d3c` (11 décembre 2026).

Chaque item indique une priorité, le problème utilisateur qu'il résout et une
justification précise : soit un besoin écrit dans l'issue #1, soit un manque
constatable dans le code (fichier et ligne). Aucun item n'est une promesse
inventée.

Priorités :

- **P0** — nécessaire pour que l'issue #1 soit considérée comme livrée.
- **P1** — fort levier, incohérence visible ou risque réel pour l'utilisateur.
- **P2** — confort, extension, ou travail plus lourd à planifier.

## 1. Source : issue #1

L'issue a été relue avec `gh issue view 1` le 11 décembre 2026. Le réseau était
disponible.

- Titre : **Skills creation and integration system**
- État : ouverte, label *Planned Feature*, auteure `Lukiloke`.
- Corps, tel quel :

> # Allow users to build their own skills containing custom prompts
> # Allow users to attach tools to the skills they make
> # Import/export skills

Traduction et portée :

1. **Créer ses propres skills avec un prompt personnalisé.**
2. **Attacher des outils aux skills créés.**
3. **Importer et exporter des skills.**

Le point 3 est livré. Le point 2 l'est aussi : le frontmatter `tools:` filtre
les schémas offerts au modèle et `allow:` / `permissions:` resserrent les
commandes autorisées. Le point 1 n'est livré qu'à moitié : un `SKILL.md` écrit à
la main fonctionne, mais rien dans l'application ne guide sa création ni son
édition.

## 2. État réel du code

Relecture à l'œil neuf de `rust-port/src/` (23 modules). Aucun `TODO`, `FIXME`,
`todo!` ou `unimplemented!` ne reste dans les sources. La suite de tests couvre
l'agent, le provider, les sessions, les skills, les sous-agents et le web
(172 tests unitaires + 1 e2e, serveurs HTTP factices, aucun réseau).

Déjà livré et vérifié par les tests :

- **Skills** : parsing `SKILL.md` (`skills.rs:196`), trois racines
  projet/utilisateur/exécutable, `tools:`, `allow:`, `permissions:`,
  import/export JSON, marketplace de quatre skills (`skills.rs:645`), scan
  heuristique et installation protégée par le scan (`skills.rs:701`).
  Commandes : `/skills show|rm|export|import|marketplace|scan|install` et
  `/skill <nom>`.
- **Interfaces** : shell plein écran avec trois thèmes, REPL `--classic`, et
  interface web locale `--web` (jeton, streaming, approbations, file de
  messages éditable, tiroir marketplace, thèmes).
- **Agent** : boucle d'outils avec budget, outils shell et fichiers natifs,
  trois modes de permission, sous-agents en arrière-plan, instructions projet.
- **Sessions** : sauvegarde automatique, reprise, export, compaction, coût.

Ce que l'interface web expose aujourd'hui (`web.rs:344-560`) : page unique,
`/api/state`, `/api/send`, `/api/queue`, `/api/approve`, `/api/interrupt`,
`/api/theme`, `/api/save`, `/api/skills`, `/api/skills/scan`,
`/api/skills/install`, `/api/skills/remove`, `/api/skill`. Il n'y a pas de route
pour créer, éditer, lister ou reprendre une session.

## 3. Features candidates

### A. Skills et issue #1

| ID | Feature | Prio | Problème utilisateur | Justification | Dépend de |
|---|---|---|---|---|---|
| A1 | `/skills new` : création guidée (nom, description, outils, motifs autorisés, prompt), validation puis écriture | **P0** | L'utilisateur doit écrire du YAML et connaître le frontmatter pour créer un skill ; l'issue demande l'inverse | Issue #1, point 1. Aucune variante de création dans `commands.rs` (`Command::Skills` ne gère que show/rm/export/import). La sérialisation existe déjà : `skills.rs:402 install`, `skills.rs:415 render_skill`, validation `skills.rs:196 parse_skill` | Aucun bloquant ; il faut une saisie multi-ligne et un affichage d'erreur |
| A2 | `/skills edit <nom>` : modifier description, outils, `allow`, permissions et prompt, puis réécrire le fichier | **P0** | Corriger un skill existant oblige à rouvrir le fichier à la main ; les outils changent souvent | Issue #1, points 1 et 2. `SkillStore` n'expose que `remove` (`skills.rs:144`) ; `install(..., replace=true)` sait déjà réécrire | A1 (même formulaire et mêmes validations) |
| A3 | Création et édition depuis le tiroir web | **P1** | Le marketplace web installe mais ne permet pas de créer un skill, alors que l'issue vise la création | Issue #1, point 1. Les routes `/api/skills*` (`web.rs:465-560`) ne proposent que lire, scanner, installer, retirer | A1, pour partager une fonction `skills::create` et éviter deux logiques |
| A4 | Skill rédigé par le modèle, relu avant écriture | **P2** | Capturer un workflow que l'agent vient d'exécuter demande encore de tout retaper | Extension hors issue #1, mais réutilise A1 et la modale d'approbation ; le prompt complet doit être affiché avant écriture | A1 |
| A5 | Index de marketplace distant (URL `index.json`) | **P2** | Le catalogue intégré est petit et figé ; partager des skills passe par un export manuel | Manque constatable : `catalog()` est une constante (`skills.rs:645`), aucune URL distante dans la configuration | Décision de format et de signature ; le scan dangereux doit rester bloquant |
| A6 | Catégories dans le tiroir marketplace | **P2** | Quatre entrées passent, mais un index distant devient illisible à plat | Extension ; le tiroir affiche une liste unique (`web_assets.rs`) | A5 |

### B. Interface web

| ID | Feature | Prio | Problème utilisateur | Justification | Dépend de |
|---|---|---|---|---|---|
| B1 | Lister, reprendre et renommer une session depuis le web | **P1** | `--resume` ne fonctionne qu'au démarrage ; changer de session impose de relancer le serveur | `SessionStore::list` existe (`sessions.rs:264`), `/api/save` existe, mais aucune route de session (`web.rs:344-560`) | Décider si le serveur garde une session unique ou plusieurs |
| B2 | Bouton « Always allow » dans la modale d'approbation | **P1** | Une commande répétée redemande à chaque tour dans le web, alors que le terminal propose « toujours » | `web.rs:743` ne renvoie que `Confirmation::Yes` ou `No` ; le shell expose `Always` (`tui.rs:484`) | Réutiliser la liste `ALWAYS` de `agent.rs` |
| B3 | Recherche dans le transcript et citation vers le composeur | **P2** | Retrouver une réponse ou citer un passage dans une longue session est impossible | Aucune recherche dans la page ; le transcript est reconstruit à chaque poll (`web_assets.rs`) | Aucun |
| B4 | Revue de diff avant une écriture | **P2** | `write_file` et `edit_file` s'appliquent immédiatement ; une erreur n'est visible qu'après coup | Les outils natifs écrivent directement (`tools.rs`), aucune étape de diff | Décider la présentation et le point d'approbation |
| B5 | Mode plan (étapes proposées, écritures bloquées jusqu'à validation) | **P2** | L'agent peut écrire avant que l'utilisateur ait validé l'approche | Extension hors issue #1 ; la modale d'approbation fournit déjà le point de blocage | B4 ou un état de tour dédié |

### C. Terminal et expérience

| ID | Feature | Prio | Problème utilisateur | Justification | Dépend de |
|---|---|---|---|---|---|
| C1 | File de messages dans le TUI | **P1** | Taper pendant un tour ne fait rien : le prompt est masqué (`tui.rs:1091`). Le web, lui, met en file et laisse éditer | La file n'existe que dans `web.rs` (`Queue`) ; aucune structure équivalente côté TUI | Extraire `Queue` dans un module partagé et l'afficher au-dessus du prompt |
| C2 | Markdown dans le transcript plein écran | **P1** | Le shell plein écran affiche les marqueurs `#`, `**`, backticks ; `--classic` les rend déjà | `tui.rs:829 transcript_lines` construit des lignes de texte brut ; `render.rs:265 render_markdown` existe pour le REPL | Adaptateur `render` → lignes ratatui |
| C3 | Cartes d'outils repliables et copiables | **P2** | La sortie est tronquée et rien ne permet de voir la suite | `tui.rs` tronque la sortie des cartes ; aucun état de focus ou d'expansion | Modèle de défilement avec carte active |
| C4 | Sélecteur de sessions au clavier | **P2** | Choisir une session demande de taper un numéro ou un nom | `/sessions` liste et reprend par argument (`commands.rs`, TUI), pas de sélection visuelle | Aucun |

### D. Agent et outils

| ID | Feature | Prio | Problème utilisateur | Justification | Dépend de |
|---|---|---|---|---|---|
| D1 | Checkpoints et `/undo` par tour | **P1** | Une écriture native ratée ne se répare pas ; l'utilisateur perd son fichier | Aucun instantané dans `tools.rs` ; les écritures sont immédiates. Taille L | Choisir copie ou Git ; interface `/undo` |
| D2 | Client MCP stdio | **P2** | L'agent ne peut pas utiliser d'outils externes ; l'ensemble des schémas est fixe | Aucun module `mcp` ; `provider::tool_schemas` est statique | Fusion de schémas ; politique d'approbation pour un outil externe ; format `/mcp` |
| D3 | Hooks `PreToolUse` / `PostToolUse` | **P2** | Un projet ne peut pas lancer son linter ou bloquer une commande sans modifier le cœur | Aucun module de hooks ; `agent.rs` appelle les outils directement | Décider observer, bloquer ou réécrire ; mêmes portes de permission |
| D4 | Modèle et budget par sous-agent | **P2** | Un worker coûteux ou long ne peut pas être limité séparément | `SubagentManager` ne porte que la politique de permission ; le budget est global (`config.rs`) | Schéma de configuration par worker |
| D5 | Modèle et budget par skill | **P2** | Un skill étroit ne peut pas imposer un petit modèle ou peu de tours | `Skill` n'a pas de champ modèle/budget (`skills.rs:44`) | Décision de compatibilité du frontmatter |
| D6 | Reprise d'un flux SSE coupé | **P2** | Une coupure réseau perd la réponse en cours | `provider.rs` ne relance que la requête, pas la lecture ; aucun identifiant de reprise | Support côté fournisseur ; comptabilité de requête |

### E. Sessions

| ID | Feature | Prio | Problème utilisateur | Justification | Dépend de |
|---|---|---|---|---|---|
| E1 | Verrou de session (un seul écrivain) | **P1** | Deux terminaux ouverts sur la même session s'écrasent silencieusement | `sessions.rs` ne contient aucun verrou ; l'écriture atomique protège le fichier, pas la concurrence | Fichier de verrou ou verrou consultatif ; nettoyage d'un verrou périmé |
| E2 | Titres de session lisibles | **P2** | La liste affiche des horodatages, pas le sujet de la conversation | `SessionStore::list` renvoie `(SystemTime, String)` (`sessions.rs:264`) ; aucun titre dérivé du premier tour | Aucun |
| E3 | Reprise du skill actif | **P2** | Reprendre une session perd le skill sélectionné | `SessionSettings` ne conserve pas le nom du skill ; la reprise repart sans skill | Décider si le prompt est relu ou figé |

### F. Providers et modèles

| ID | Feature | Prio | Problème utilisateur | Justification | Dépend de |
|---|---|---|---|---|---|
| F1 | `/models` : lister les modèles du point d'accès | **P2** | Deviner un nom de modèle est l'erreur la plus fréquente au premier lancement | `provider.rs` n'appelle que `/chat/completions` ; aucun `GET /models` | Aucun |
| F2 | Estimation de coût en euros/dollars | **P2** | `/cost` donne des jetons, pas un prix | Seuls les compteurs de jetons existent (`provider.rs`, panneau Activité du web) | Table de prix par modèle dans la configuration |
| F3 | Profils de fournisseurs nommés | **P2** | Basculer entre un point d'accès local et un distant impose d'éditer `config.json` | Un seul `base_url`/`model`/`api_key` par configuration (`config.rs`) | Versionner le schéma de configuration |

### G. Sécurité et robustesse du terminal

| ID | Feature | Prio | Problème utilisateur | Justification | Dépend de |
|---|---|---|---|---|---|
| G1 | Restauration du terminal sur panique et arrêt brutal | **P1** | Une panique ou un arrêt forcé peut laisser le shell inutilisable | Seul `Screen::drop` restaure (`tui.rs:211`) ; aucun hook de panique ni de signal | Restauration accessible depuis un hook ; `unsafe` interdit |
| G2 | Annulation immédiate face à un fournisseur silencieux | **P2** | Ctrl+C et Stop n'agissent qu'au prochain octet ; un flux muet attend le délai HTTP | `parse_stream` teste le drapeau avant `read_line` bloquant (`provider.rs:396-415`) ; délai global de 600 s (`provider.rs:22`) | Lecture avec délai court ou fil d'événements séparé |
| G3 | Journal d'audit des commandes | **P2** | Après un run autonome, aucune trace locale des commandes exécutées et des décisions | Aucun journal dans `tools.rs`/`agent.rs` | Emplacement et rotation |

### H. Tests et distribution

| ID | Feature | Prio | Problème utilisateur | Justification | Dépend de |
|---|---|---|---|---|---|
| H1 | Test de fumée PTY versionné | **P2** | L'interface plein écran est vérifiée par un harnais jetable, pas par la CI | Les tests utilisent des serveurs factices et des unités ; aucun test PTY dans le dépôt | Pilote ConPTY, décision CI |
| H2 | CI Linux et macOS | **P1** | Seul Windows/MSVC a tourné ici ; les chemins Unix ne sont pas vérifiés | Le workflow existe (`.github/workflows/rust.yml`) mais la matrice n'est pas prouvée | Runner CI, vérification des chemins de permission |
| H3 | Test d'intégration avec un vrai fournisseur, optionnel | **P2** | La compatibilité n'est prouvée que contre un serveur factice | Tous les tests sont hors ligne ; aucun test réel | Clé fournie par le propriétaire ; secret CI |

## 4. Dépendances et points bloquants

- **A1 → A2 → A3** : une seule fonction de création/validation doit servir les
  trois surfaces. Sans cela, le web et le TUI divergeront sur les règles de nom
  et sur l'échappement du prompt.
- **A1** : le prompt contient des retours à la ligne ; `render_skill`
  (`skills.rs:415`) écrit le corps tel quel. Il faut tester un prompt multi-ligne
  et un nom invalide avant de livrer.
- **A5** : un index distant introduit du contenu non fiable. Le scan existant
  doit rester obligatoire et le verdict « dangerous » doit continuer d'exiger
  une confirmation explicite.
- **B1** : le serveur web ne gère qu'une session en mémoire. Ajouter la liste
  impose de décider si un serveur peut changer de session ou s'il faut un
  serveur par session.
- **C1** : extraire `Queue` de `web.rs` touche les deux interfaces ; le faire
  avant d'ajouter d'autres fonctions au web évite une seconde réécriture.
- **D1 (checkpoints)** : gros morceau. Il faut choisir entre copie de fichiers
  et Git, et définir ce qu'un `/undo` restaure exactement (fichiers seulement,
  ou aussi la conversation).
- **D2 (MCP)** : un outil externe doit passer la même porte de permission que
  `bash`, et un skill avec `tools:` ne doit pas voir ces outils par accident.
- **E1** : le verrou doit être relâché proprement sur arrêt brutal ; un verrou
  périmé ne doit pas bloquer une session pour toujours.
- **G1** : la restauration doit rester sans `unsafe`, conformément à
  `AGENTS.md`. Le gestionnaire de signaux existant (`ctrlc`) peut aider.
- **H2** : les tests de permissions et de processus utilisent des chemins
  spécifiques à Windows ; la CI Unix peut révéler des échecs réels.

## 5. Hors périmètre

- Déploiement multi-utilisateur ou hébergé, comptes et synchronisation cloud.
- Marketplace public avec comptes, notes et modération.
- Extensions IDE, voix, génération d'images.
- Fournisseurs non compatibles OpenAI.
- Garantie antivirus : le scan de skills est heuristique et doit rester présenté
  comme un avertissement, jamais comme une protection.
- Installateurs signés, mises à jour automatiques, paquets système.

## 6. Ordre conseillé

1. **Issue #1** : A1, A2, puis la correction de la documentation de `/skills`.
2. **Cohérence des interfaces** : B2, C1, A3.
3. **Sécurité et quotidien** : E1, G1, B1, C2.
4. **Extensions lourdes** : D1, D2, D3, puis le reste en P2.

## 7. Corrections constatées pendant la relecture

Statut après la passe de correction du 11 décembre 2026.

Corrigé, avec un test ou une reproduction avant/après :

- `SKILLS_USAGE` et `HELP` (`commands.rs:59` et `:64`) ne mentionnaient pas
  `marketplace`, `scan` ni `install`, et `HELP` omettait `/session rename`.
  Corrigé dans `1270f2b` ; un test compare désormais les chaînes à la liste des
  sous-commandes acceptées.
- `/skills show|rm|scan|install|import` sans argument répondait « no skill named
  '' » dans le REPL classique. Corrigé dans `f50d535` ; le TUI vérifie aussi
  l'existence avant de demander une suppression.
- `install_catalog` réutilisait l'existence du dossier comme drapeau de
  remplacement : `/skills install` et le marketplace écrasaient sans demande un
  skill modifié.   Corrigé dans `0a5d826` ; le remplacement est une décision
  séparée, confirmée dans les deux terminaux. Le web signale ensuite un
  dossier présent mais illisible (`on_disk`) et propose un bouton « Replace »
  avec une boîte de confirmation, pour qu'un install ne finisse pas sur un
  « already exists » sans issue.
- Un nom d'outil inconnu dans `tools:` (par exemple `bsh`) ne correspondait à
  aucun schéma et l'agent ne recevait plus aucun outil, sans message. Corrigé
  dans `2800464` ; le parsing et l'import refusent un outil inconnu.
- `--web-port` sans `--web`, ou sans valeur, était ignoré et le shell terminal
  démarrait. Corrigé dans `e2a7fe2` ; les deux cas sortent avec le code 2.

Manques fonctionnels, volontairement non implémentés ici et renvoyés à la
roadmap :

- « Always allow » dans la modale web (item B2) : le terminal le propose
  (`tui.rs:484`), le web non (`web.rs:743`). C'est une fonction à ajouter, pas
  un défaut de comportement existant.
- Routes de session dans le web (item B1) : `/api/save` existe, mais lister ou
  reprendre une session est une fonctionnalité absente, pas une régression.
- File de messages dans le TUI (item C1) : le web l'a, le terminal non. C'est un
  manque, pas un bug du terminal.

Par conception :

- Le scan de skills est heuristique ; il ne remplace pas un antivirus.
