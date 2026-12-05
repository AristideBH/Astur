# Repère de redimensionnement : plan d'implémentation (2026-12-05)

Spec : `docs/superpowers/specs/2026-12-05-repere-resize-design.md` (validée).
Statut : **plan, à valider avant tout code**. Rien n'est committé.

## Avant de commencer
1. Créer la branche de travail depuis la PR 52 : `feat/theme-app-icon-on-51`
   (locale, = fork `feat/theme-app-icon`). Ne pas travailler sur `fix/dpi-move`.
   Les numéros de ligne ci-dessous viennent de `fix/dpi-move` : rechercher par nom.
2. Relire `CLAUDE.md` (« Hooks are sacred » : pas d'allocation, pas de
   `SetWindowPos` dans le hook sans mesure) et `AGENTS.md`.
3. `plan/animations.md` n'a pas pu être vérifié (version publique périmée) :
   s'en tenir à CLAUDE.md / AGENTS.md.
4. Build avec `Astur-dev\env.sh`. Test sur la config de test (touche Win).
   Aucune modification de la config Astur de l'utilisateur, aucun arrêt de son
   Astur, sans accord.

## État actuel (à remplacer)
`crates/astur/src/main.rs` :
- `MARK_LEN`, `MARK_THICK`, `MARK_TOP_LIFT` (~714-726).
- `set_marker_shape` (région L, `SetWindowRgn`), `show_marker`, `hide_marker`
  (~2105-2156), appelés par `WM_RBUTTONDOWN` (~2508), `WM_MOUSEMOVE` (~2593),
  `WM_RBUTTONUP` (~2643). Le rect vient de `GetWindowRect`.
- Classe `astur_marker`, pinceau rouge, `SetLayeredWindowAttributes(..., 200)`
  (~26303-26351). La fenêtre sert de cible aux messages internes : **ne pas la
  renommer ni la supprimer**. Settings la cherche par nom
  (`astur-settings/src/main.rs` ~10093).

## Tâches

### T1. Config `[resize_marker]` (`crates/astur-config/src/lib.rs`)
- Ajouter à la struct de config : `marker_color` (enum `Accent | Light | Dark |
  Custom(u32)`), `marker_radius` (`Auto | Px(u32)`), `marker_thickness` (u32),
  `marker_gap` (u32), `marker_fade` (bool).
- Défauts : `accent`, `auto`, épaisseur 3, espacement 2, fondu actif ; bornes
  (ex. épaisseur 1-12, espacement 0-24, rayon 0-32) clampées au parsing.
- Parseur : lire la section `[resize_marker]` en suivant le motif des sections
  existantes ; valeur invalide = défaut, sans erreur bloquante.
- Modèle de config (~1823 et ~2002) : documenter la section et remplacer
  « red bracket marker » dans le texte d'aide (~2002) et dans l'aide console
  (`main.rs` ~26528).
- Diff de rechargement à chaud : ajouter les clés au `diff!` (~4009) pour que le
  rechargement les prenne en compte.
- Tests unitaires : défauts, parse de chaque mode de couleur, rayon `auto`/px,
  valeurs hors bornes, section absente.

### T2. Résolution couleur et rayon (`crates/astur/src/main.rs`)
- Fonction pure `marker_rgb(cfg, theme_light, sys_accent) -> u32` :
  `Accent` suit `accent_source` (même source que `focused_border` = `accent`,
  voir `SYS_ACCENT`/`read_sys_accent` ~3574) ; `Light`/`Dark` fixes ; `Custom`.
- Fonction pure `marker_radius_px(cfg, window_state, dpi) -> i32` :
  manuel = valeur × DPI ; `auto` = 8 px (Windows 11), 4 px petit arrondi,
  0 sur Windows 10, fenêtre maximisée ou sans arrondi. Si la fenêtre est
  maximisée, `IsZoomed` suffit. Heuristique à valider à la main (T7).
- Tests unitaires sur les fonctions pures (pas d'appel Win32).

### T3. Rendu ARGB (module pur, sans Win32)
- Nouveau module (ex. `marker_render.rs`) : `render_arc(w, h, corner, radius,
  thickness, len, rgb) -> Vec<u32>` en ARGB prémultiplié, anticrénelé (champ de
  distance signée sur un quart d'arc + deux bras droits), **extrémités rondes**.
- Rayon 0 : le tracé devient un L à angles droits avec bouts ronds.
- Tests unitaires : symétrie des 4 coins, alpha dans [0,255], pixels opaques au
  centre du trait, transparence ailleurs, épaisseur 1 et DPI élevé.

### T4. Fenêtre `astur_marker` en `UpdateLayeredWindow`
- Supprimer `SetLayeredWindowAttributes` et `SetWindowRgn` ; la fenêtre reste
  `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE`.
- Au premier placement : fabriquer le DIB section et appeler
  `UpdateLayeredWindow` (taille + position + alpha global + `ULW_ALPHA`).
  Mouvements suivants : `UpdateLayeredWindow` avec position seule
  (pas de nouveau bitmap), sans `SetWindowPos`.
- **Contrainte hook** : le calcul du bitmap ne doit ni allouer ni être lourd sur
  `mouse_proc`. Option retenue : bitmaps des 4 coins préparés **hors hook**
  (au démarrage et au rechargement de config, pour le DPI courant et le DPI
  d'un moniteur au clic), stockés derrière un garde atomique ; le hook ne fait
  que choisir le bon et appeler `UpdateLayeredWindow`. Si le DPI du clic n'a pas
  de cache, repli sur un rendu ponctuel, à mesurer (T7).
- Retirer `MARK_THICK` ; garder `MARK_LEN` (longueur des bras) mis à l'échelle
  par `dpi_px`/`drag_dpi()`. Remplacer `MARK_TOP_LIFT` par l'espacement `gap`.

### T5. Position sur le bord visible
- Au clic (`WM_RBUTTONDOWN`) : `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)`
  pour le rect visible ; repli sur `GetWindowRect` si l'appel échoue. Un seul
  appel par glisser. Pendant le glisser, le coin suit le rect calculé comme
  aujourd'hui, décalé de la différence mesurée au clic.
- Décaler l'arc de `gap` vers l'intérieur/extérieur selon la spec.

### T6. Fondu
- Fondu d'entrée et de sortie piloté par un `WM_TIMER` de `marker_wndproc`
  (hors hook) : alpha global 0 → cible, puis cible → 0 puis `SW_HIDE`.
  Durée courte (~120 ms à fixer au test), constante nommée.
- `hide_marker` ne cache plus tout de suite : démarre le fondu de sortie. Un
  nouveau glisser pendant un fondu de sortie annule le timer et repart.
- `fade = false` : apparition/disparition instantanées.

### T7. Mesure et vérifications
- Mesurer le temps de `mouse_proc` avant/après (méthode de CLAUDE.md,
  « Measure before/after ») sur `WM_RBUTTONDOWN` et `WM_MOUSEMOVE`.
- Tests manuels (config de test) : les 4 coins, Windows 11, fenêtre maximisée,
  appli sans arrondi, DPI 100 % et 150 % sur deux moniteurs, thème clair/sombre,
  accent Astur et accent Windows, couleur libre, fondu on/off, rayon manuel,
  grande épaisseur, glisser très court.
- Valider que Settings trouve toujours `astur_marker` (fonction ~10093) et que
  la sortie propre de l'appli fonctionne.
- `cargo fmt`, `cargo clippy`, `cargo test` sur les deux crates touchées.

### T8. Settings (`crates/astur-settings/src/main.rs`)
- Dans la page Appearance, bloc « Resize marker » dans le « More options »
  repliable (`more_options`, ~4391), sur le modèle de `focused_border`
  (~1890-1920) : choix `Accent | Light | Dark | Custom` avec sélecteur de
  couleur, rayon `Auto`/valeur, curseurs épaisseur et espacement, case fondu.
- Ajouter les clés à l'écriture de la config (~6317) et à l'aperçu si nécessaire.
- Mettre à jour les captures « Full- » des tests visuels (~11664) si le bloc
  change la page ; sinon vérifier qu'ils passent.

## Ordre et dépendances
T1 → T2 → T3 (indépendants entre eux après T1) → T4 → T5 → T6 → T8 → T7 final.
Chaque tâche : un commit séparé (sur demande de l'utilisateur seulement).

## Accord requis avant
Création de branche, commit, push, PR, installation/téléchargement, arrêt ou
remplacement de l'Astur de l'utilisateur, modification de sa config Astur.

## Risques
- Coût du hook : bitmaps préparés hors hook ; si le DPI du clic est absent du
  cache, mesure obligatoire avant de garder le repli.
- Heuristique du rayon `auto` : pas d'API ; erreurs possibles sur certaines
  applis, d'où le réglage manuel.
- `plan/animations.md` non vérifié.
