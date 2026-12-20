# harnais (Rust) — fonctionnalités

Liste de décision, regroupée par thème. Elle distingue ce qui est **livré et
vérifié** par un test automatisé, ce qui est **livré mais non vérifié**, et ce
qui reste **à faire**. La vérification actuelle est hors ligne : un serveur HTTP
local imite l'API OpenAI, sans clé ni réseau externe. Un vrai fournisseur, un
installeur ou un terminal Windows réel ne sont donc pas couverts par les tests.

Priorités : **P0** nécessaire pour l'usage quotidien, **P1** fort levier,
**P2** confort ou extensibilité, **P3** plus tard.

## 1. Conversation et modèle

| Fonctionnalité | Statut | Priorité | Preuve ou raison |
|---|---|---|---|
| Tour complet compatible OpenAI, streaming SSE et boucle d'outils | Livré et vérifié hors ligne | P0 | `src/e2e.rs` exécute 3 requêtes : outil, résultat renvoyé au modèle, réponse finale. |
| Prompt système, historique et schémas d'outils dans chaque requête | Livré et vérifié hors ligne | P0 | Le test inspecte `messages`, `tools` et `model` reçus par le stub. |
| `/model` persiste le choix et la requête suivante l'utilise | Livré et vérifié | P0 | Le test relit `config.json`, puis vérifie le `model` de la requête suivante. |
| `/compact` résume l'ancien contexte en gardant le dernier tour | Livré et vérifié | P0 | Le test vérifie la réduction, la présence du résumé et du dernier échange intact. |
| Comptage des tokens (`/cost`) | Livré et vérifié pour l'accumulation | P2 | Test provider de `usage()` ; l'affichage de la commande n'est pas testé séparément. |
| `AGENTS.md` / `CLAUDE.md` injectés par requête | Livré et vérifié pour `AGENTS.md` | P1 | Le test vérifie le marqueur dans la requête et son absence du fichier de session. |
| Niveaux de raisonnement (`/think`) | Livré, non vérifié | P2 | Le champ de requête est construit mais aucun test ne vérifie le JSON final. |
| Reprise d'un stream interrompu | À faire | P2 | Le client ne reprend pas une réponse coupée ; il faut un protocole de reprise. |

## 2. Skills (issue #1)

| Fonctionnalité | Statut | Priorité | Preuve ou raison |
|---|---|---|---|
| Format `SKILL.md` + front matter, prompt et métadonnées | Livré et vérifié | P0 | Tests de parsing et de rejet des fichiers incomplets. |
| Découverte projet / utilisateur / exe, le projet gagne | Livré et vérifié | P0 | Test de priorité entre skill projet et skill utilisateur. |
| Prompt du skill et instructions projet par requête seulement | Livré et vérifié | P0 | Le test E2E vérifie les marqueurs dans la requête et leur absence du JSON de session. |
| `tools:` filtre réellement les schémas offerts | Livré et vérifié | P0 | Le test E2E vérifie que seuls `read_file` et `write_file` sont offerts. |
| `allow:` / `permissions` restreignent la politique globale | Livré et vérifié | P0 | Tests unitaires : un skill ne peut pas élargir les permissions. |
| Export/import JSON versionné, installation atomique | Livré et vérifié | P1 | Test de round-trip export/import et d'installation. |
| Commandes `/skills`, `/skill`, `/skills show|rm` | Livré et vérifié | P1 | `tests/session_cli.rs` lit la liste réelle (`nom · description · tools`), le prompt de `show`, et prouve que `rm` conserve le skill sur `n` puis supprime son dossier sur `y`. |
| Marketplace (`/skills marketplace|catalog|scan|install`) | Livré, vérifié unitairement | P2 | Tests `remote_skills`, `remote_skill`, `install` et `install_catalog` ; le téléchargement réel n'est pas exercé. |
| Un modèle ou un budget propre à un skill | À faire | P3 | Utile pour des skills coûteux, mais aucun besoin immédiat démontré. |

## 3. Outils et permissions

| Fonctionnalité | Statut | Priorité | Preuve ou raison |
|---|---|---|---|
| Outil shell `bash` et trois modes de permission | Livré et vérifié | P0 | Tests des préfixes, des refus et de l'annulation. Ce ne sont pas des frontières de sécurité. |
| `read_file` / `write_file` | Livré et vérifié de bout en bout | P0 | Le modèle les demande, le fichier est écrit, le contenu est relu et renvoyé. |
| `edit_file` (remplacement unique) | Livré et vérifié | P1 | Test du round-trip et du refus d'une occurrence ambiguë. |
| `glob` / `grep` | Livré, non vérifié | P1 | Implémentés, sans test dédié dans cette passe. |
| Approbations `y` / `n` / `a=always` et aperçu `git diff --stat` | Livré et vérifié | P1 | `an_always_answer_runs_the_command_again_without_asking` couvre `a` contre `yes`. `the_approval_preview_shows_only_real_pending_changes` vérifie le vrai compte de lignes dans un dépôt de test, l'absence d'aperçu sur un arbre propre, une commande de lecture et un dossier hors dépôt. `the_modal_shows_the_pending_git_diff_preview` prouve le rendu dans le modal TUI et `the_web_approval_shows_the_pending_git_diff_preview` prouve l'aperçu dans l'état et la boîte d'approbation web, effacé après la réponse. |
| Écritures natives sans approbation shell | Livré, décision à trancher | P1 | Choix produit assumé : elles ne passent pas par la politique shell. À valider ou aligner. |

## 4. Sous-agents

| Fonctionnalité | Statut | Priorité | Preuve ou raison |
|---|---|---|---|
| `spawn_subagent`, `subagent_status`, résultat | Livré et vérifié hors ligne | P1 | Tests agent et E2E : le worker répond, la barre le compte, `/subagents result` retrouve son résultat. |
| Compteur `agents: N` dans la barre d'état | Livré et vérifié | P1 | Le test observe 1 au lancement puis 0 à la fin, sans intervention manuelle. |
| Approbations remontées au terminal principal | Livré et vérifié | P1 | Tests de refus par EOF et Ctrl+C ; le worker ne reste pas bloqué. |
| Limite de 4 sous-agents actifs | Livré et vérifié | P2 | Test `four_running_workers_fill_the_limit_and_a_fifth_is_refused` : quatre workers réellement bloqués remplissent le registre, le cinquième spawn est refusé et n'ajoute rien. |
| `/subagents cancel` | Livré et vérifié | P2 | Tests `a_cancelled_worker_refuses_to_run_its_next_command` (la commande suivante est refusée), `cancelling_a_finished_worker_is_refused` (un worker fini n'est plus annulable) et le message « no running subagent » vérifié dans le binaire. |
| Modèle ou budget de tours par sous-agent | À faire | P2 | Contrôle des coûts et des workers trop bavards. |

## 5. Sessions et persistance

| Fonctionnalité | Statut | Priorité | Preuve ou raison |
|---|---|---|---|
| Autosave par conversation et reprise | Livré et vérifié | P0 | Test processus : `--resume` recharge le bon fichier. |
| `/session rename` puis reprise du nouveau nom | Livré et vérifié | P0 | Test processus : le fichier est renommé, puis `--resume renamed` le recharge. |
| `/sessions rm` avec confirmation | Livré et vérifié | P1 | Test processus : le fichier choisi disparaît. |
| Élagage des autosaves sans supprimer la session active | Livré et vérifié | P0 | Test processus avec 55 autosaves plus récents et test unitaire dédié. |
| Export/import et réparation d'un échange d'outils incomplet | Livré et vérifié | P1 | Tests de sanitisation et de round-trip. |
| Reprise des permissions, du niveau de réflexion et du dossier | Livré et vérifié | P1 | Tests unitaires ; le modèle actif reste celui de la session, par choix. |
| Verrou de session inter-processus | Livré et vérifié | P0 | `SessionLock` refuse une seconde instance et reprend un verrou dont le PID est mort. Tests `one_process_holds_the_session_directory` et `a_lock_from_a_dead_process_is_reclaimed`. |

## 6. CLI et interface terminal

| Fonctionnalité | Statut | Priorité | Preuve ou raison |
|---|---|---|---|
| `--resume [nom]` | Livré et vérifié | P0 | Test processus sur le binaire réel. |
| Mode headless, `--context`, `--permissions`, `--yes` | Livré et vérifié pour le parseur et l'agent | P1 | Tests du parseur et de la boucle headless ; pas de test processus complet. |
| Interface plein écran : rail, transcript, activité, saisie, barre d'état | Livré, vérifié dans un PTY | P0 | Un ConPTY réel lance le binaire : trois panneaux, tour avec outil, changement de thème, redimensionnement et sortie à 0. Le rendu n'est pas jugé automatiquement. Depuis `--tui` : le lancement sans drapeau ouvre la fenêtre native. |
| Fenêtre native et page web (`--window`, `--web`) | Livré, vérifié par tests de page | P1 | Routes `/api/*` testées (`the_custom_pickers_drive_the_hidden_selects`, `the_permission_select_posts_to_the_route`), page testée dans les trois thèmes et trois largeurs (`the_page_survives_every_theme_and_width`) et capturée dans la vraie fenêtre WebView2. |
| Mode de repli `--classic` et REPL pour les pipes | Livré et vérifié | P1 | `main.rs` garde le REPL existant quand stdin/stdout n'est pas un terminal, ou avec `--classic`. |
| Trois thèmes (`orbit`, `atelier`, `flux`) via `/theme` | Livré, vérifié dans un PTY | P1 | Parsing, palettes et sauvegarde testés ; les trois thèmes repeignent la nouvelle mise en page et le choix est relu dans `config.json`. |
| `--version`, `--help`, erreurs d'usage | Livré et vérifié | P2 | `help_and_version_answer_without_a_config_file` : `--help`/`-h` sortent à 0 avec la ligne d'usage, `--version`/`-V` avec la version du paquet, sans `config.json`. `help_and_version_after_headless_stay_task_text` verrouille le cas inverse : après `--headless`, les quatre écritures restent du texte de tâche. |
| Complétion des commandes et des chemins | Livré et vérifié | P1 | Tests de complétion et de préfixe commun. |
| Saisie multi-ligne (Ctrl+J) et menu `/` | Livré, non vérifié | P2 | Pas de test d'entrée terminal pour ces interactions. |
| Rendu Markdown en streaming et barre d'état | Livré, non vérifié visuellement | P1 | La logique est testée ; aucun test ne juge le rendu réel Windows. |
| Rollback d'un tour interrompu par Ctrl+C | Livré et vérifié | P0 | Test de l'annulation et du marqueur `interrupted`. |

## 7. Livraison et qualité

| Fonctionnalité | Statut | Priorité | Preuve ou raison |
|---|---|---|---|
| `cargo fmt`, tests, clippy `-D warnings`, build release | Livré et vérifié localement | P0 | Les quatre commandes passent sur Windows/MSVC. |
| CI Rust Linux + Windows | Livré, non vérifié | P1 | Les workflows existent mais n'ont pas tourné sur GitHub dans cette passe. |
| `build.sh` et `release.yml` pour les binaires Rust | Livré, non vérifié | P1 | Non exécutés ici ; la release locale compile seulement. |
| Build macOS / Linux | Non vérifié | P1 | Aucune machine de ce type n'a construit le binaire dans cette passe. |
| Installeurs (MSI, winget, Homebrew, paquets Linux) | À faire | P2 | Un binaire nu suffit pour l'instant ; nécessaire pour une distribution large. |
| Documentation architecture, README, AGENTS.md | Livré | P2 | Présents et cohérents avec le code. |

## 8. Prochaines fonctionnalités à décider

| Fonctionnalité | Priorité | Pourquoi maintenant |
|---|---|---|
| Client MCP stdio (`/mcp`, outils externes) | P1 | Le registre d'outils existe ; c'est le prochain gain d'écosystème. Il faut choisir le format de configuration et la politique d'approbation. |
| Hooks Pre/PostToolUse | P1 | Permet lint, formatage et garde-fous sans modifier le cœur. Il faut décider s'ils bloquent, modifient ou seulement observent. |
| Checkpoints et `/undo` avant les tours d'écriture | P1 | Les outils natifs écrivent directement ; une snapshot par tour limite les dégâts. Il faut choisir copie de fichiers ou commit Git. |
| Test de fumée contre un vrai fournisseur | P1 | Le stub prouve le câblage, pas la compatibilité avec un modèle réel. Nécessite une clé fournie par le propriétaire. |
| Reprise de stream et reconnexion | P2 | Coûteux à spécifier ; utile sur les longues réponses et les réseaux instables. |
| Verrou de session inter-processus | P2 | Devient utile dès que deux terminaux travaillent dans le même dossier. |
| Modèle et budget par sous-agent | P2 | Contrôle direct du coût et des boucles. |

## Couverture réellement exercée

- `cargo test --all-targets` : **256 tests** dans le binaire, **4 tests pty**
  et **12 tests processus** dans `tests/`, tous verts.
- Le test E2E vérifie : requête, prompt système, `AGENTS.md`, skill, filtrage
  des outils, cycle `write_file`/`read_file`, résultat renvoyé au modèle,
  session sur disque sans fuite de prompts, `/model`, `/compact`, compteur et
  résultat de sous-agent.
- Le test processus vérifie : `--resume`, `/session rename`, `/sessions rm`,
  l'élagage qui protège la session active, `--help`/`--version` sans config,
  ces mêmes drapeaux après `--headless` (traités comme tâche), la liste
  `/skills` avec le prompt de `show`, la suppression d'un skill sur `y` et sa
  conservation sur `n`, et le refus de `/subagents cancel` sur un identifiant
  inconnu.
- **Non exercé** : appel à un fournisseur réel, réseau externe, rendu visuel
  Windows, build macOS/Linux, GitHub Actions, installeurs, MCP, hooks et
  checkpoints.
