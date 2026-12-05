# Repère de redimensionnement : design (2026-12-05)

Statut : **à valider par l'utilisateur**. Aucun code, aucun commit.

## Objectif
Remplacer le repère rouge en L (angles droits, `SetWindowRgn`) affiché pendant
le redimensionnement (touche principale + clic droit) par un repère esthétique
qui indique **le coin saisi**.

## Décisions validées
- **Rôle** : indiquer le coin saisi.
- **Forme** : arc de coin lissé qui épouse l'arrondi de la fenêtre, extrémités
  arrondies, largeur du trait et espacement (écart au bord) réglables.
- **Couleur** : modes `accent` (défaut, suit `accent_source`), `light`, `dark`,
  ou couleur libre `#hex`.
- **Rayon** : `auto` (déduit : 8 px Windows 11, 4 px petit arrondi, 0 sur
  Windows 10 / maximisé / applis sans arrondi) ou valeur manuelle en px.
- **Position** : bord visible via `DWMWA_EXTENDED_FRAME_BOUNDS` (et non
  `GetWindowRect`), appelé une seule fois au clic.
- **Fondu** à l'apparition et à la disparition.
- **Rendu** : `UpdateLayeredWindow` avec bitmap ARGB précalculé au clic
  (anticrénelage, bouts ronds). Le déplacement ne fait que repositionner ; le
  fondu joue sur l'alpha global. Aucun redessin sur `WM_MOUSEMOVE`.
- **Config** : clés à plat préfixées `resize_marker_*` (le fichier de config n'a pas de sections ; choix validé), voir ci-dessous.
- **Base** : PR 52 (`feat/theme-app-icon`, thème et accent).

## Clés de config proposées
```toml
# resize_marker_* (flat keys: the config file has no sections)
resize_marker_color = "accent"   # accent | light | dark | "#rrggbb"
resize_marker_radius = "auto"    # auto | nombre de px
resize_marker_thickness = 3      # largeur du trait, px (à l'échelle DPI)
resize_marker_gap = 2            # espacement au bord visible, px (à l'échelle DPI)
resize_marker_fade = true        # fondu entrée/sortie
```
Valeurs par défaut et bornes (min/max) : à fixer au plan. Le texte du modèle de
config qui parle de « red bracket marker » doit être mis à jour.

## Settings
Bloc « Resize marker » dans le « More options » (repliable) de la page
Appearance, sur le modèle du choix couleur / « Windows accent » de
`focused_border`. Page exacte à confirmer ; le mécanisme existe déjà
(`more_options`, `crates/astur-settings/src/main.rs` ~4391).

## Contraintes
- « Hooks are sacred » (CLAUDE.md) : tout appel ajouté sur le thread des hooks
  doit être mesuré. Le bitmap est calculé au clic ; mesurer ce coût.
- La fenêtre `astur_marker` sert de cible aux messages internes et Settings la
  cherche par nom : ne pas la supprimer ni la renommer.
- Mise à l'échelle DPI via `dpi_px` / `DRAG_DPI`, échantillonné au clic.
- Souris uniquement, comme aujourd'hui.

## Points ouverts
- **`plan/animations.md` n'a pas pu être vérifié** : la dernière version publique
  (v2.1.1, `f133cee`) est périmée et ne traite pas du repère. Les règles à jour
  sont dans CLAUDE.md et AGENTS.md ; à relire avant l'implémentation.
- Fiabilité de la déduction du rayon `auto` (aucune API) : à tester sur
  Windows 11, maximisé, et applis sans arrondi.
- Durée et courbe du fondu, valeurs par défaut, bornes : à fixer au plan.
- Comportement quand le fondu est désactivé ou quand le coût sur le hook est
  trop élevé.
