# Commandes clavier/souris — VIctory (AZERTY)

Lanceur : **Keyboard layout** = `AZERTY` (défaut) ou `QWERTY`. Mode PC actif avec **Mouse and keyboard = On** (`VICTORY_KBM_PC=1`).
La manette fonctionne toujours en parallèle : ses boutons et ceux du clavier sont fusionnés.

## Correspondance AZERTY ↔ QWERTY
| Action | AZERTY | QWERTY |
|---|---|---|
| Avancer / reculer / gauche / droite | Z / S / Q / D | W / S / A / D |
| Couverture / frein à main (RB) | **A** | Q |
| Mini-carte agrandie / roue des personnages (croix bas) | **W** | Z |

Toutes les autres touches sont identiques dans les deux dispositions.

## À pied
| Touche | Action (bouton manette) |
|---|---|
| Z Q S D | Se déplacer (stick gauche) |
| Souris | Caméra (stick droit) ; clic dans la fenêtre = capture de la souris |
| I J K L | Caméra au clavier (stick droit, secours) |
| Clic gauche | Tirer / frapper (RT) |
| Clic droit | Viser (LT) |
| Clic molette, C, Verr. Maj, H | Regarder derrière / spécial (R3) |
| Maj gauche / droite, bouton latéral 1 de la souris | Sprint (A) |
| Espace (ou X) | Sauter / grimper (X) |
| R, bouton latéral 2 de la souris | Recharger / mêlée (B) |
| F | Entrer dans un véhicule / en sortir (Y) |
| E (ou →) | Interagir / parler (croix droite) |
| G (ou ←) | Lancer / action contextuelle (croix gauche) |
| M (ou ↑) | Téléphone (croix haut) |
| W (ou ↓) | Mini-carte / roue des personnages (croix bas) |
| Tab | Roue des armes (LB) |
| A | Couverture (RB) |
| Ctrl gauche / droit | S'accroupir / furtivité (L3) |
| V | Changer de caméra (View) |
| P, Échap | Pause / carte (Menu) ; Échap libère aussi la souris |
| F2 ou ² (touche sous Échap) | Activer/désactiver la capture de la souris |

## En véhicule
| Touche | Action |
|---|---|
| Z Q S D | Diriger (stick gauche) |
| Clic gauche | Accélérer (RT) |
| Clic droit | Freiner / marche arrière (LT) |
| A | Frein à main (RB) |
| Ctrl | Klaxon (L3) |
| C, clic molette | Regarder derrière (R3) |
| F | Sortir du véhicule (Y) |
| V | Changer de caméra |
| Tab | Roue des armes / radio (LB) |
| Souris | Caméra |

## Menus
| Touche | Action |
|---|---|
| Entrée, bouton latéral 1 de la souris | Valider (A) |
| Retour arrière, bouton latéral 2 de la souris | Retour / annuler (B) |
| Flèches | Naviguer (croix) |
| Échap, P | Ouvrir / fermer le menu (Menu) |
| Tab | Onglet précédent (LB) ; A : onglet suivant (RB) |

Les actions associées aux boutons dépendent du jeu ; elles suivent les commentaires de `PC_BUTTONS`.

## Personnalisation
Dans le champ **Key bindings** du lanceur (ou `KeyBinds=` dans victory.ini), écrire `touche=action` séparés par `;`.
Une touche réassignée perd son ancienne fonction, ce qui évite les conflits.

- Touches : une lettre ou un chiffre, `0xNN` (code virtuel Windows), `Esc`, `Tab`, `Enter`, `Back`, `Space`, `Up`, `Down`, `Left`, `Right`, `LShift`, `RShift`, `LCtrl`, `RCtrl`, `Caps`.
- Actions : `Menu`, `View`, `A`, `B`, `X`, `Y`, `Up`, `Down`, `Left`, `Right` (croix), `LB`, `RB`, `L3`, `R3`, `Forward`, `MoveBack`, `MoveLeft`, `MoveRight`, `LT`, `RT` (hors mode PC), `None` (désactiver la touche).

Exemple : `E=Y;F=Right` échange « entrer dans un véhicule » et « interagir ».
