# Rustyveg — note d'architecture

> Objectif : un logiciel de montage libre, écrit en Rust, qui garde **ce qui fait préférer Vegas
> à Premiere Pro** — pas une copie de Vegas. Formats de fichiers maison, pas d'import `.veg`.
> Priorités : vélocité, SFX, Pan/Crop, transitions, effets vidéo.

## 0. L'ADN à garder (et ce qu'on ne copie pas)

Les principes qui guident chaque choix d'interface :

1. **Tout se passe sur la timeline.** Poignées de fondu aux coins de l'événement, chevauchement =
   fondu enchaîné, enveloppes (vélocité, volume, pan, opacité) dessinées directement sur l'événement.
2. **Zéro cérémonie.** Pas de séquence ni de chutier imposés : on glisse un fichier, il est sur la
   timeline ; cadences, tailles et formats mélangés sans conversion préalable.
3. **La vitesse au bout de la souris.** Ctrl + glisser le bord d'un événement change sa vitesse ;
   l'enveloppe de vélocité fait les rampes.
4. **Les outils sont sur l'événement.** Boutons FX et Pan/Crop sur l'événement lui-même.
5. **Un vrai moteur audio.** Précision à l'échantillon, effets de piste, fondus enchaînés automatiques.
6. **Le clavier d'abord.** Les raccourcis de Vegas (`S` fractionner, `J`/`K`/`L`, pavé numérique,
   rognage au clavier…), `Ctrl+Z` illimité, édition ondulante facultative.
7. **Léger et stable.** Ouverture instantanée, peu de concepts, et aucun crash qui fait perdre du travail.

Ce qu'on ne reprend pas : le code, les ressources graphiques, les noms de préréglages, et les
défauts (fenêtres modales bloquantes, dépendance au GPU sans repli, plug-ins dans le même processus).

**Vegas 2026 comme référence, en boîte noire.** Le droit français autorise celui qui a la licence
d'un logiciel à l'observer, l'étudier et le tester pendant son utilisation normale pour en comprendre
les principes (art. L122-6-1 III du CPI). On s'en sert donc pour **mesurer** (rendus de projets de
test, comparés image par image et échantillon par échantillon), pas pour le décompiler : du code
dérivé d'un désassemblage exposerait tout le projet libre à une plainte. L'API de script officielle
de Vegas peut générer ces projets de test automatiquement.

## 1. Verdict de l'exploration

**C'est faisable, et Rust est un bon choix — mais pas pour les raisons qu'on croit.**

- Les cinq fonctions prioritaires ne sont *pas* la partie difficile. Le prototype de ce dépôt
  les implémente toutes, testées, en environ 5 000 lignes sans aucune dépendance, et rend la démo
  en 640×360 à **40 images/s sur CPU** avec un flou de mouvement à 6 sous-images (Ryzen 9 9900X).
- Les parties difficiles d'un logiciel de montage sont ailleurs : **décodage** précis à l'image près
  (GOP longs, cadence variable des téléphones), **lecture temps réel** synchronisée A/V,
  **pipeline GPU**, et une **timeline** aussi réactive que celle de Vegas.
- Le gain principal de Rust est la **stabilité** : pas de corruption mémoire, parallélisme vérifié
  par le compilateur. Mais la stabilité vient surtout de l'architecture : isoler ce qui plante.

## 2. Pourquoi Vegas plante, et la réponse de Rustyveg

Causes souvent citées par la communauté Vegas (à confirmer avec vos propres crashs) :

| Cause de plantage dans Vegas | Réponse de Rustyveg |
|---|---|
| Plug-in tiers (OFX, VST) qui plante **dans** le processus de Vegas | Plug-ins **hors processus** (comme les onglets d'un navigateur). Un plug-in qui plante est désactivé, le projet survit. |
| Décodage de fichiers exotiques, cadence variable (OBS, téléphones) | FFmpeg lancé en **processus séparés** (`ffprobe`, `ffmpeg`, images brutes par tubes) : un fichier qui fait planter le décodeur ne touche pas l'éditeur. Cadence variable rendue constante au décodage, rotation des téléphones appliquée. |
| Accélération GPU / pilotes (le fameux « désactive le GPU ») | GPU via `wgpu` avec **repli automatique sur le moteur CPU** de ce prototype ; tests qui comparent GPU et CPU image par image. |
| Projet perdu ou corrompu après un crash | **Journal d'opérations** append-only écrit à chaque modification + sauvegarde atomique (écriture puis renommage). Rouvrir = rejouer le journal. |
| Mémoire qui gonfle sur les longues sessions | Caches bornés (LRU) avec budget mémoire explicite ; possession Rust, pas de fuite par oubli. |
| Projet incohérent qui plante au milieu d'un rendu | `Project::validate()` refuse le rendu **avant** de commencer, avec la liste des problèmes. |

## 3. Ce que contient le prototype

```
rustyveg/
├── crates/rveg-core     temps exact, courbes, enveloppes, vélocité      (0 dépendance)
├── crates/rveg-video    rendu CPU de référence : Pan/Crop, transitions, effets, générateurs, étalonnage ; shaders WGSL
├── crates/rveg-audio    tampons, sources, effets (EQ, compresseur, porte, délai, réverb), SFX
├── crates/rveg-media    import/export par FFmpeg hors processus : analyse, accès image exact, son, encodage
├── crates/rveg-engine   projet sérialisable, registre, édition, annuler/rétablir, rendu vidéo et audio, export
├── crates/rustyveg-app  l'éditeur : timeline, aperçu, panneaux ancrables, mixeur, Pan/Crop, Couleur, oscilloscopes, lecture (egui + cpal), moteur GPU (wgpu)
├── crates/rustyveg-cli  rendu en ligne de commande : PNG, WAV, Y4M, export MP4/MOV
├── packaging/           paquet Windows (zip, installeur Inno Setup), publication, notes de version
└── .github/workflows/   tests à chaque envoi, publication à chaque étiquette vX.Y.Z
```

Chaîne de rendu d'une image (fonction **pure** du projet et du temps → rendu parallèle,
aperçu identique à l'export) :

```
média ─▶ vélocité + rééchantillonnage ─▶ étalonnage d'événement (+ couches) ─▶ FX d'événement ─▶ Pan/Crop
      ─▶ fondu / transition ─▶ étalonnage + FX de piste ─▶ opacité + mode de fusion
      ─▶ composition (bas → haut) ─▶ étalonnage + FX de sortie ─▶ (× N sous-images si flou de mouvement)
```

Chaîne audio (avec état, par blocs de 512 échantillons) :

```
événements (gain, fondus, fondus enchaînés auto) ─▶ FX de piste ─▶ volume/pan de piste
      ─▶ bus maître ─▶ FX maître ─▶ volume maître
```

Choix de fond qui comptent pour la suite :

- **Temps en flicks** (`i64`, 1/705 600 000 s) : exact pour 23,976 → 240 i/s et 44,1 → 192 kHz.
  Couper/déplacer un événement ne décale jamais d'une image.
- **Une seule abstraction d'enveloppe** (`Envelope<T>`) pour tout : volume, vélocité, rayon de flou,
  cadre de Pan/Crop complet. Les six courbes de Vegas (Linear, Fast, Slow, Smooth, Sharp, Hold).
- **Effets vidéo sans état** : condition du rendu parallèle et de l'accès aléatoire.
- **Effets audio en deux parties** (description sauvegardée / processeur DSP), comme CLAP et VST3 :
  héberger des plug-ins externes plus tard ne changera pas le modèle.
- **Images flottantes à alpha prémultiplié** : fondus et bords transparents corrects.

## 4. Les priorités

### 4.1 Vélocité

**Fait.** Enveloppe −100 % … +1000 % avec les six courbes, débit de lecture d'événement, bouclage.
La position source est l'intégrale de la vitesse ; comme chaque courbe est un polynôme de degré ≤ 3,
la règle de Simpson donne l'intégrale **exacte** de chaque segment (pas de dérive, même sur des
heures). Rééchantillonnage « image la plus proche » ou « mélange » ; flou de mouvement par
suréchantillonnage temporel (sources haute cadence type capture 240 i/s → vrai flou).
Voir `out/velocite.png` et `out/images/1_velocite_400pc.png`.

**À faire.**
- Interpolation par **flux optique** pour des ralentis fluides depuis une source 30/60 i/s
  (classique type Farnebäck, ou réseau RIFE — licence MIT — via ONNX Runtime).
- **Nombre de sous-images adaptatif** : proportionnel à la vitesse (à 400 % on voit encore les
  6 positions de l'aiguille ; il en faudrait ~24, inutile à 20 %).
- Outils d'edit : accrocher les points d'enveloppe aux marqueurs de beat de la musique,
  préréglages de rampes (« ease in/out »), affichage de la position source sous la courbe.

### 4.2 SFX (audio)

**Fait.** Événements audio, fondus et **fondus enchaînés automatiques** au chevauchement (comme
Vegas), enveloppes de volume et de balance (le côté quitté se replie dans l'autre, à puissance
constante : § 7), chaîne d'effets de piste et maître : égaliseur paramétrique
(biquads RBJ, mêmes bandes que l'EQ de piste Vegas), compresseur, porte de bruit, délai, réverb
(Freeverb). Bruitages synthétisés (whoosh, impact) et petit synthé pour la démo. Pistes muettes ou
en **solo** (le solo audio ne coupe que l'audio, le solo vidéo que la vidéo). **Mixeur** : une
tranche par piste audio (fader en dB, balance, M/S, effets) et le bus maître ; vu-mètres
stéréo alimentés par les crêtes du mixage réellement joué (`Levels`), maintien de crête 1,5 s,
chute 24 dB/s, témoin de saturation au-delà de 0 dBFS. **Enveloppes de piste dessinées sur la
timeline**, comme dans Vegas : volume (graduation des faders, bas = silence) et balance (gauche
en haut) sur les pistes audio, opacité sur les pistes vidéo ; affichées par `V` / `P` ou le menu de
l'en-tête (l'affichage est enregistré dans le `.rveg`), elles passent devant les événements :
glisser la ligne déplace le segment, double-clic = point, clic droit = courbe, valeurs rondes,
suppression.
Voir `out/forme_onde.png` : les whooshes tombent pile au milieu des transitions.

**À faire.**
- Hébergement **CLAP** et **VST3** hors processus (le SDK VST3 est passé sous licence MIT avec la
  version 3.8 fin 2025 — à confirmer au moment de l'intégration), compensation de latence.
- Bus et envois auxiliaires, rééchantillonnage (`rubato`), étirement temporel / hauteur
  (Signalsmith Stretch, MIT ; Rubber Band, GPL).
- Navigateur de banque de SFX avec pré-écoute et glisser-déposer, cache de formes d'onde.

### 4.3 Pan/Crop

**Fait.** Cadre animé (centre, largeur, hauteur, rotation) avec images clés et courbes, modes
« contenir » (bandes) et « remplir », étirement optionnel, suréchantillonnage 4×4 au dézoom
(équivalent qualité « Optimale »). Voir la séquence photo de la planche contact.

**À faire.** Masques de Bézier (onglet Masque de Vegas), lissage des trajectoires (« smoothness »),
saisie numérique, mouvement de piste 2D/3D, suivi de mouvement.

### 4.4 Transitions

**Fait.** Transition = chevauchement de deux événements sur une piste, avec courbe de progression.
Fondu enchaîné, fondu par couleur, volet linéaire, iris, horloge, poussée, zoom avec flou radial.
Sur la timeline, le chevauchement est dessiné par-dessus les deux plans (voile ambré, courbes en X) :
c'est un fondu enchaîné classique par défaut ; pour un autre effet, on glisse une transition du
panneau sur le chevauchement (il s'entoure de jaune quand elle y tomberait). Les fondus d'entrée et
de sortie ont une barre verticale jaune à leur limite, à glisser sur toute sa hauteur ; sans fondu,
on la tire du coin supérieur de l'événement. Un clic droit sur la barre, dans un fondu ou dans un
chevauchement choisit sa courbe (linéaire, rapide, lente, douce, nette).
Le son a aussi sa courbe de fondu enchaîné par événement : le son qui entre la suit, celui qui
sort suit sa réciproque (retournée dans le temps), comme Vegas. Par défaut, rapide : la puissance
reste à 0,5 dB près constante entre deux sons différents (le « +3 dB » de Premiere ou Resolve) ;
douce garde le niveau d'un même son raccordé. Les fondus tirés d'un bord prennent, comme dans
Vegas, rapide à l'entrée et lente à la sortie pour le son, douce pour l'image (§ 7).

Toutes tournent aussi sur la carte graphique (shaders WGSL, § 5.1).

**À faire.** Transitions définies par **fichiers shader** chargés à chaud
(la collection gl-transitions, majoritairement sous licence MIT — à vérifier une par une — se
convertit en WGSL avec `naga`) ; préréglages ; prévisualisation animée dans le navigateur.

### 4.5 Effets vidéo

**Fait.** 13 effets animables : luminosité/contraste, correcteur colorimétrique, noir et blanc,
sépia, négatif, flou gaussien, netteté, lueur, incrustation chromatique, vignettage, pixellisation,
tremblement procédural, code temporel. Chaînes sur événement, piste et sortie.

Tous sauf le code temporel tournent aussi sur la carte graphique (§ 5.1).

**À faire.** Code temporel sur la carte (texte) ; hébergement **OFX** hors processus pour réutiliser les plug-ins
achetés (Boris FX, NewBlue…). La couleur (LUT, pipeline linéaire, oscilloscopes) a désormais sa
propre section, ci-dessous.

### 4.6 Colorimétrie : étalonner sans quitter Rustyveg

C'est ce qui manque le plus à Vegas : un vrai outil de correction et d'étalonnage. L'objectif est
de ne plus jamais passer par After Effects ou DaVinci Resolve pour la couleur.

**État (étape 5, terminée)** : les points 1 à 8 sont faits, suivi des fenêtres, looks prêts à
l'emploi et sortie HDR compris. Les compléments encore possibles sont signalés point par point
(« À faire »). Le moteur est `rveg_video::color`, `rveg_video::secondary`, `rveg_video::matching`,
`rveg_video::tracking` et `rveg_video::looks` (couverts par des tests d'exactitude). L'interface
est faite des modules `color_ui`, `layers_ui`, `looks_ui`, `gallery`, `tracker` et `scopes` de
l'éditeur. L'étalonnage est enregistré dans le `.rveg` (champ
`grade` d'un événement ou d'une piste, `video_output_grade` du projet) et suit les coupes et les
rognages.

1. **Pipeline couleur exact.** Calcul en flottant, sans écrêtage dans la chaîne (seule l'entrée
   d'une LUT est bornée à son domaine). L'exposition et la balance des blancs se font en lumière
   linéaire, l'offset, le contraste et les roues log en ACEScct.
   - Entrée — **fait** : l'espace est lu dans le fichier (HLG, PQ, Rec.2020, via ffprobe) ou choisi
     à la main. Choix possibles : Rec.709, sRGB, Rec.2020, HLG, PQ, S-Log3 / S-Gamut3.Cine et
     S-Gamut3, V-Log / V-Gamut, Log C3 / AWG3, Log C4 / AWG4, Canon Log 2 et 3 / Cinema Gamut,
     D-Log / D-Gamut, N-Log, F-Log et F-Log2 / F-Gamut, Apple Log (iPhone), Blackmagic Film
     Gen 5 / Wide Gamut, RED Log3G10 / RED Wide Gamut, DaVinci Intermediate / Wide Gamut,
     ACEScct. Les gamuts passent en AP1 par matrices exactes, avec adaptation de Bradford. Les
     courbes sont testées : aller-retour, gris 18 % publiés, continuité aux raccords.
   - Décodage : une source de plus de 8 bits (log, HDR, ProRes, HEVC 10 bits) est lue en 10 bits
     (`x2rgb10le`, même débit que le 8 bits, sans surcoût mesuré), ou en 16 bits si elle a une
     transparence ; les images fixes en 16 bits. Plus de marches dans les dégradés étalonnés.
   - Sources log et HDR : un rendu filmique (courbe ACES approchée) adoucit les hautes lumières.
     On peut le couper.
   - Précision : calcul exact pour chaque pixel, sans LUT intermédiaire. Un cube 33³ s'écartait de
     0,2 sur du V-Log. Coût sur 24 fils (Ryzen 9 9900X) : ~26 ms pour une image 1080p avec un
     étalonnage complet.
   - Sortie — **fait** : SDR Rec.709, ou HDR (propriétés du projet, champ `hdr` du `.rveg`) :
     HDR10 PQ ou HLG, Rec.2020, crête de 600 à 4000 cd/m² (1000 par défaut).
     - Image de travail : même codage qu'en SDR (primaires Rec.709, gamma 2,4), 1,0 étant le blanc
       de référence (203 cd/m², BT.2408) ; elle monte au-delà jusqu'à la crête et sort des
       primaires Rec.709 par des valeurs négatives. Titres, générateurs, effets et sources SDR
       n'ont rien à changer : leur blanc tombe sur 203 cd/m².
     - Rendu des sources « scène » vers la crête au lieu du filmique SDR : PQ passe tel quel, HLG
       par l'OOTF de BT.2100 (gamma 1,2 à 1000 cd/m²), le log par un épaulement doux (linéaire
       jusqu'à la moitié de la crête) ; le gris 18 % tombe sur 26 cd/m². Une source PQ ou HLG
       ressort identique d'un projet de même sortie (testé, bout en bout par l'export).
     - Export (`Hdr::encode`) : Rec.709 → Rec.2020, écrêtage à la crête, PQ ou HLG (OOTF inverse),
       envoyé en 16 bits à FFmpeg ; HEVC Main 10 en 4:2:0 ou ProRes 422 HQ, étiquettes BT.2020 /
       ST 2084 ou ARIB B67. En HEVC PQ, métadonnées HDR10 dans le flux : écran de mastering
       P3-D65 à la crête, MaxCLL = crête (l'image ne la dépasse jamais). H.264 reste SDR : le choix
       passe en HEVC. Le ProRes SDR est lui aussi nourri en 16 bits.
     - Étiquettes : posées sur les images par `setparams`, car ce FFmpeg remplace les options de
       sortie par celles des images filtrées (« unknown ») ; les exports SDR n'étaient pas
       étiquetés BT.709 avant.
     - Aperçu : l'écran de l'éditeur est SDR ; au-delà de 0,75 × le blanc, les hautes lumières
       sont ramenées en douceur sous 1,0 (la crête juste sur 1,0, teintes gardées par le rapport
       des composantes). La pipette défait cet adoucissement. Les vignettes des looks et la
       galerie montrent l'image de la même façon.
     - **À faire** : métadonnées HDR10 en ProRes (le MOV n'a que les étiquettes), MaxFALL mesuré,
       Dolby Vision ; affichage HDR réel sur un écran HDR (la surface d'egui est en 8 bits).
2. **Panneau « Couleur »** (onglet ancrable, Alt+G), sur l'événement, la piste ou la
   sortie. **Fait**, en entier :
   - roues Lift / Gamma / Gain / Offset ;
   - roues log (ombres, tons moyens, hautes lumières) aux plages réglables ;
   - exposition, température / teinte, contraste avec pivot, saturation, vibrance ;
   - pipette de balance des blancs, qui retrouve la couleur de la source sous l'étalonnage en
     cours (inversion par Newton) ;
   - courbes RVB + luminance ;
   - courbes Teinte/Teinte, Teinte/Saturation, Teinte/Luminance, Luminance/Saturation et
     Saturation/Saturation. Un clic dans l'aperçu pose le point de la courbe sur la couleur
     cliquée. Les courbes sont monotones (Fritsch–Carlson) et ne dépassent pas leurs points.
3. **Oscilloscopes en direct** (onglet ancrable, Ctrl+Maj+O). **Fait** :
   - forme d'onde de luminance et parade RVB ;
   - vecteurscope, avec les cibles à 75 % et la ligne des tons chair ;
   - histogramme ;
   - zébras sur les hautes lumières écrêtées.

   Ils lisent l'image affichée, donc à la qualité d'aperçu et en 8 bits. Projet HDR : forme
   d'onde, parade, histogramme et zébras lisent le signal de l'image — la luminance de chaque
   composante sur l'échelle PQ, graduée en cd/m² (10, 100, 1000…), blanc de référence et crête
   soulignés — et non l'aperçu adouci ; les zébras marquent ce qui atteint la crête. Le
   vecteurscope garde l'image vue. **À faire** :
   - diagramme CIE avec les gamuts, et signalement du hors-gamut ;
   - oscilloscopes superposés à l'aperçu ;
   - mesure en flottant sur l'image pleine.
4. **Corrections secondaires.**
   - **Fait** : qualificateur TSL. Il isole une couleur (une peau, un ciel) par plages de teinte
     (circulaire), de saturation et de luminance, aux bords adoucis.
     - Pipette et « Élargir » dans l'aperçu : il montre alors l'image qui entre dans la couche.
     - Affinage du masque : flou (trois passes de flou en boîte, rayon en fraction de la hauteur,
       donc identique en aperçu et à l'export), puis nettoyage des noirs et des blancs.
     - Inversion.
   - **Fait** : fenêtres adoucies, ellipse, rectangle, polygone et dégradé (distance signée, bord
     d'une largeur fixe).
     - Unités : la hauteur de l'image, depuis son centre. Une fenêtre ne dépend donc ni de la
       résolution de l'aperçu ni de celle de la source.
     - Animables, inversibles, réunies par maximum.
     - Placées à la souris dans l'aperçu, à travers le Pan/Crop du clip.
   - **Fait** : suivi de mouvement des fenêtres (`rveg_video::tracking`,
     `rveg_engine::track_window`, module `tracker` de l'éditeur).
     - Calcul : des coins de Shi-Tomasi dans la fenêtre, suivis d'une image à la suivante par
       Lucas-Kanade pyramidal (15 × 15 pixels, 4 niveaux), vérifiés par un aller-retour (écart
       < 1 pixel). Le mouvement d'ensemble, une similitude, est estimé par RANSAC (tirages
       déterministes) puis affiné par moindres carrés. Les mouvements s'enchaînent d'image en
       image, et celui d'une image prédit le suivant.
     - Il porte sur la position, et au choix la taille et la rotation. Il lit la luminance de la
       source réduite à 960 pixels de côté, dans le repère des fenêtres (avant effets et Pan/Crop).
       Un dégradé suit l'image entière.
     - Enregistrement : champ `track` de la fenêtre, une clé par image suivie (4 nombres :
       déplacement, échelle, angle). Il s'ajoute à sa place animée, qui reste réglable : la
       déplacer dans l'aperçu décale tout le suivi. Coupes et rognages l'emportent.
     - Interface : en avant ou en arrière, jusqu'au bord du clip ou d'une image. Le calcul tourne
       sur un fil à part, le curseur et l'aperçu suivent, Échap arrête. Une étape d'historique,
       que Ctrl+Z pendant le suivi annule en entier. Relancer depuis le curseur ne refait que la
       suite. En arrière, les images sont lues par paquets de 24, dans l'ordre, pour ne pas
       relancer le décodeur à chaque image.
     - Mesures (Ryzen 9 9900X) : un objet en 720p qui traverse l'image, tourne de 43° et grossit
       de 30 % en 5 s est suivi à 1–4 pixels près, à 0,2 % près en taille et 0,5° près en angle,
       en 3,2 s pour 149 images (décodage compris). Sur des images de synthèse, l'écart est de
       0,02 pixel en 8 images.
     - Limites : la dérive s'accumule d'image en image (pas d'image de référence) ; le suivi
       s'arrête si l'objet sort, est caché ou change trop (on replace la fenêtre et on relance) ;
       pas de perspective ; sur un clip seulement, pas sur une piste ni la sortie.
5. **Couches de correction** — **fait**.
   - Une pile sous la correction primaire, appliquée sur l'image déjà rendue (Rec.709).
   - Chaque couche a sa correction (roues, réglages, courbes), son opacité animable et un masque :
     le qualificateur × la réunion des fenêtres × l'opacité.
   - En série, une couche lit le résultat de la précédente. En parallèle, elle lit la même image,
     et les écarts s'additionnent.
   - L'intensité de l'étalonnage dose aussi les couches.
   - Vue du masque dans l'aperçu (surbrillance ou noir et blanc), demandée au rendu par
     `Quality::mask_view`.
   - Plus lisible qu'un graphe de nœuds, et suffisant pour l'essentiel des usages.
   - Limites : l'export en LUT, la pipette de balance des blancs de la primaire et l'inversion ne
     portent que sur la correction primaire. Une couche ne peut pas recevoir de LUT.
   - Coût : ~70 ms pour une image 1080p avec deux couches (secondaire flouté, deux fenêtres),
     contre ~25 ms pour la primaire seule. L'aperçu, réduit, reste fluide.
6. **Comparer et harmoniser.**
   - **Fait** : avant / après partagé, avec un rideau qu'on glisse dans l'aperçu (le rendu « avant »
     garde la conversion de la source).
   - **Fait** : copier / coller l'étalonnage, aussi vers toute la sélection.
   - **Fait** : galerie d'images de référence (onglet « Galerie », module `gallery`).
     - Une image vient de l'aperçu (Ctrl+Alt+G, avec l'étalonnage du clip) ou d'un fichier (une
       photo, l'image d'un film), lu par FFmpeg.
     - Double-clic : elle remplace l'« avant » du rideau, pour comparer un plan à la référence.
     - « Reprendre son étalonnage » le pose sur le clip ou la sélection.
     - Gardée entre les projets dans `%APPDATA%\Rustyveg\galerie` (un `.json` et des pixels 8 bits
       bruts, 960 pixels de côté au plus).
   - **Fait** : « Égaliser sur ce plan » (`rveg_video::matching`, `rveg_engine::match_event`).
     - Une image est résumée par sept quantiles par canal, des ombres aux hautes lumières, et par
       sa chrominance (médiane, 90ᵉ centile), mesurés sur l'image réduite à 72 pixels de côté.
     - L'égalisation cherche, par moindres carrés (Levenberg-Marquardt, dérivées numériques), les
       roues lift, gamma, gain et la saturation qui donnent au plan les statistiques de la
       référence. Le reste de l'étalonnage du plan (entrée, exposition, courbes, LUT, couches)
       est gardé et compté. Le résultat est un réglage ordinaire, posé au curseur s'il est animé.
     - La référence : une image de la galerie, ou un autre clip avec son étalonnage (clic droit
       sur ce clip, les clips à égaliser étant sélectionnés avec lui).
     - Le calcul tourne sur un fil à part, en une fraction de seconde. Une seule étape
       d'historique pour toute la sélection.
     - Limites : on compare l'image du clip étalonné, sans ses effets, son Pan/Crop ni
       l'étalonnage de sa piste ou de la sortie. Les roues restent dans leur disque : deux plans
       très différents ne se rejoignent qu'en partie (l'écart restant est affiché).
7. **LUT `.cube`** — **fait** :
   - 1D ou 3D, interpolation tétraédrique ;
   - avant l'étalonnage (LUT de caméra) ou après (look) ;
   - intensité animable ;
   - export de l'étalonnage d'un plan en cube 33³.

   **Looks prêts à l'emploi** — **fait** (`rveg_video::looks`, section « Looks » du panneau
   Couleur) : Blockbuster, Ciné doux, Pellicule chaude, Délavé, Sans blanchiment, Couleurs pop,
   Été, Hiver, Nuit américaine, Thriller, Procédé croisé, Noir et blanc, Sépia.
   - Faits maison avec nos outils, pas en LUT : un look est une couche de correction (deux pour
     le sépia, la saturation passant après les roues), nommée « Look : … », posée au bas de la
     pile. Il reste exact sur toutes les sources, se règle et s'anime comme une couche ; son
     intensité est l'opacité de ses couches. En choisir un autre le remplace et garde
     l'intensité ; les autres couches restent.
   - Contraste par courbes en S et virages par les roues lift / gamma / gain, sur l'image vue :
     ni noirs écrasés sous zéro ni couleurs saturées sorties de la gamme (testé sur six
     couleurs, dont un vert et un bleu saturés).
   - Vignettes calculées sur un fil à part, sur l'image au curseur sans le look posé : l'image
     du clip étalonné (sans effets ni Pan/Crop), ou celle du projet pour une piste ou la sortie.
8. **Animation** — **fait**. Tout s'anime par images clés au curseur, roues comprises (◇ à côté de
   chaque réglage). Exemple : un étalonnage qui suit un changement de lumière.

La référence de calcul est sur le processeur, couverte par des tests d'exactitude. Le moteur GPU
(étape 6, § 5.1) calcule l'étalonnage primaire en WGSL : décodage des 19 espaces caméra, roues,
courbes, LUT 1D / 3D, sortie HDR. Restent sur le processeur : les couches de correction (qualificateur,
fenêtres, suivi), la vue d'un masque et les oscilloscopes.

## 5. Architecture cible

| Couche | Choix proposé | Pourquoi |
|---|---|---|
| Décodage / encodage | FFmpeg en **programmes externes** (`ffprobe`, `ffmpeg`), images brutes par tubes — fait. Plus tard : décodage matériel (`-hwaccel` D3D11VA, NVDEC…) | Tous les formats ; aucune édition de liens, donc aucune contrainte de licence et FFmpeg se met à jour à part. |
| Accès aux images | Index des images à l'import + cache LRU d'images décodées + **proxies** | Recherche précise à l'image près ; scrub fluide sur des GOP longs. |
| Rendu | `wgpu` (DX12 / Vulkan / Metal) + shaders WGSL, graphe de rendu par image — fait (§ 5.1) | Multiplateforme ; le moteur CPU actuel sert de repli et de **référence de test**. |
| Audio temps réel | `cpal` + anneau de tranches sans verrou (atomiques, sans `unsafe`), mixage dans un fil de rendu à part ; aucune allocation ni verrou dans le fil audio — fait | L'horloge audio pilote la lecture : pas de dérive A/V, et un projet lourd ne fait jamais craquer la carte son. |
| Interface | `egui` / `eframe` pour la v0, panneaux ancrables maison (module `dock`) | Itération rapide, texture `wgpu` affichée directement ; le moteur ne dépend pas de l'UI, on pourra changer. |
| Projet | Texte versionné (RON/JSON) + journal d'opérations | Lisible, diffable, migrations de schéma, annuler/rétablir et récupération après crash gratuits. |
| Plug-ins | CLAP + VST3 (audio), OFX (vidéo), effets natifs = shader WGSL + manifeste de paramètres | Les plug-ins externes sont isolés ; les natifs ne peuvent pas planter le programme. |
| Scripts | Langage embarqué (Rhai ou Lua) | L'équivalent des scripts C# de Vegas, sans dépendre de .NET. |

Lecture temps réel : thread audio maître → l'horloge demande l'image *n* → cache ou rendu GPU →
affichage. En cas de retard, on baisse la qualité d'aperçu (Brouillon / Aperçu / Bonne / Optimale,
pleine / demi / quart) comme Vegas, au lieu de désynchroniser le son.

### 5.1 Le moteur GPU

**Un graphe, deux exécutants.** `rveg_engine::plan_frame` / `plan_at` lisent les sources (décodage,
générateurs) et décrivent le reste de l'image en un graphe (`Node`) : réduction d'aperçu,
étalonnage, effet, Pan/Crop, transition, gain de fondu, pile de pistes, avant / après, moyenne
des sous-images du flou de mouvement. `rveg_engine::run` l'exécute sur le processeur : c'est la
référence. Le module `gpu` de l'éditeur exécute le même graphe sur la carte graphique (`wgpu`,
réexporté par eframe : aucune dépendance de plus). Les shaders WGSL et la description de leurs
réglages sont dans `rveg_video::gpu` (prélude, passes, étalonnage, affichage). Chaque passe est le
portage d'une fonction CPU : les effets décrivent leur noyau (`VideoFx::kernel`), les transitions
leur variante intégrée (`TransitionFx::builtin`), l'étalonnage ses réglages et tables
(`GradeOp::gpu`).

**Repli.** Ce qui n'est pas encore porté (couches de correction, vue d'un masque, code temporel,
plug-ins sans noyau GPU) passe par le processeur au milieu du graphe : l'image redescend, est
traitée, remonte. Sans carte utilisable (ou rendu logiciel seulement), après une erreur de la
carte (pilote, mémoire, carte perdue) ou si on le choisit, tout passe par le processeur. La carte
s'ouvre sur un fil à part au démarrage ; le choix GPU / CPU est sous l'aperçu, retenu dans
`%APPDATA%\Rustyveg\preferences.txt` (`RUSTYVEG_GPU=0` / `1` l'impose, `WGPU_BACKEND=dx12` choisit
l'interface graphique).

**Mémoire et envois.** Images = tampons `array<vec4<f32>>` (RVBA prémultiplié, comme `Frame`),
échantillonnées à la main pour reproduire `Frame::sample`. Plusieurs fils de rendu partagent la
carte : chacun lit et prépare ses sources en parallèle, puis calcule tant que la mémoire estimée
des images en cours tient dans 768 Mo. Une source identique (flou de mouvement d'une image fixe,
même image d'une vidéo) n'est envoyée qu'une fois. Les envois passent par des tampons de 16 Mo
réutilisés : une mémoire d'envoi neuve à chaque image plafonnait à 1,3 Go/s en 4K, contre 12 Go/s.
L'aperçu reçoit directement des pixels 8 bits (et le signal HDR des oscilloscopes) ; l'export
relit l'image flottante.

**Tests GPU = CPU** (5 tests, chaque cas comparé au moteur CPU) : Pan/Crop tourné, fondus, les 7
transitions, 4 modes de fusion, avant / après, flou de mouvement, les 13 effets en pleine qualité
et en aperçu ½, étalonnage depuis les 19 espaces caméra (courbes de teinte comprises), sortie
HDR PQ / HLG, LUT d'entrée et de sortie, couche de correction en repli, pixels d'affichage SDR et
HDR, sources partagées et sources de plus de 16 Mo. Ils passent sur Vulkan et DX12 (RTX 5070) et
sur le rendu logiciel de Windows (WARP, avec `RUSTYVEG_GPU_LOGICIEL=1`) ; sans carte, ils sont
sautés. Les machines d'intégration GitHub, sans carte, les passent sur WARP dans une étape à
part, bloquante ; un seul essai GPU à la fois (verrou), car plusieurs rendus logiciels ouverts
ensemble y plantaient (violation d'accès).

**Mesures** (RTX 5070, Ryzen 9 9900X, 1080p, deux pistes : étalonnage, Pan/Crop tourné, fondu
enchaîné) : **13 ms par image sur la carte contre 130 ms sur le processeur**, affichage compris
(10 ms contre 41 ms en aperçu ½). Il reste ~10 ms de lecture des sources sur le processeur, que la
carte n'accélère pas : l'export du projet de démonstration (générateurs, flou de mouvement à
6 sous-images) va aussi vite sur la carte que sur le processeur (~7,4 s), limité par ses
générateurs.

**À faire.** Couches de correction et oscilloscopes en WGSL ; afficher la texture de la carte sans
relecture ; envoyer les images décodées en 8 / 10 bits (4 octets par pixel au lieu de 16) ;
conversion pour l'encodeur sur la carte ; la ligne de commande rend encore sur le processeur.

## 6. Format de projet maison

Fichier texte JSON (extension `.rveg`), versionné (`"version": 1` + migrations), lisible
et comparable ligne à ligne. Il ne contient que des **données** : les effets, transitions et
générateurs y sont référencés par identifiant de plug-in (`"rveg.gaussian_blur"`) avec leurs
paramètres ; le programme les retrouve dans un registre. Un fichier inconnu ou abîmé est refusé
avec un message clair, jamais chargé à moitié.

- **Annuler/rétablir** par instantanés du document (300 étapes, copies peu coûteuses),
  **enregistré avec le projet** dans `.rveg.history` : chaque état n'y est que sa différence de
  lignes JSON avec le suivant, et le fichier n'est repris que s'il mène exactement au projet ouvert.
- **Sauvegarde atomique** : écriture dans un fichier temporaire puis renommage — un crash pendant
  l'enregistrement ne peut pas abîmer le projet existant.
- **Sauvegarde automatique** toutes les 30 s s'il y a du nouveau, dans un fichier voisin
  (`.autosave`) ; la proposition de récupération à la réouverture reste à faire.

## 7. Calibrage contre Vegas Pro 2026 (en boîte noire)

**Principe** : garder la façon de travailler de Vegas, ce que la main et l'oreille attendent, sans
reprendre ses défauts ; là où Vegas se trompe, faire mieux et le dire.

**Méthode** (18 décembre 2026, Vegas Pro 2026.0.0.143) : un script C# lancé par
`vegas2026.exe -SCRIPT:fichier.cs` construit des projets de test avec l'interface publique de
scripts de Vegas (`ScriptPortal.Vegas`), sans rien enregistrer ni désassembler, et les rend :
image blanche fondue avec chaque courbe (AVI non compressé 160 × 90, 30 im/s), signal constant
fondu, enchaîné et balancé (WAV 48 kHz en flottant 32 bits), barres de luminance Y = 16 … 254, et
une vidéo dont chaque image porte son numéro (4 chiffres en base 4) jouée avec des enveloppes de
vélocité. Les valeurs relevées sont dans les tests (`shapes_match_vegas_2026_renders`,
`frames_match_vegas_2026_renders`, `default_crossfade_matches_vegas_2026`).

1. **Courbes** — linéaire, douce (3x² − 2x³) et nette (½ + 4(x − ½)³) étaient déjà exactes.
   Rapide et lente sont des **paraboles** dans Vegas (1 − (1 − x)², x²) et non des cubiques :
   corrigé, écart < 1e-4. Un fondu de sortie est le complément (1 − courbe), comme ici. Les fondus
   vidéo (8 bits) et l'enveloppe de vélocité suivent les mêmes formes.
2. **Vélocité** — les 300 images relevées (5 courbes × 60 images) sont reproduites **à l'image
   près** : Vegas intègre exactement la vitesse, comme nous, et, rééchantillonnage désactivé, montre
   l'image source qui couvre l'instant (partie entière), comme `Resample::Nearest`.
3. **Fondus par défaut** — vidéo : douce. Son : rapide à l'entrée, lente à la sortie ; fondu
   enchaîné : rapide pour le son qui entre, sa réciproque (lente) pour celui qui sort. Repris : c'est
   à peu près la puissance constante, le choix par défaut de Premiere et Resolve aussi. Les anciens
   projets gardent leurs fondus enchaînés doux (champ absent = douce). Les fondus enchaînés vidéo
   sont désormais doux par défaut eux aussi.
4. **Balance** — Vegas (mode « ajouter les canaux », par défaut) replie le côté quitté dans l'autre :
   tout à gauche, gauche = G + D, droite = 0. Le contenu ne disparaît pas (repris : avant, la
   droite était simplement coupée), mais un son centré monte de **+6 dB** et sature vite : défaut
   **non repris**. Ici le même partage est divisé par √(1 + pan²), ce qui garde exactement la
   puissance d'un son centré (+3 dB du côté choisi).
5. **Niveaux** — Vegas 2026 lit une vidéo H.264 en RVB ordinateur (Y = 16 → 0, 235 → 255) dans
   tous les modes de pixels, préférence « plage complète en 8 bits » active par défaut ; les
   super-blancs sont écrêtés. C'est ce que fait déjà Rustyveg. L'ancien piège de Vegas (RVB studio
   16–235 en 8 bits, rendus délavés) n'a jamais été repris.
6. **Bords d'événement audio** — Vegas a une préférence de micro-fondu (10 ms) aux bords, mais
   les rendus n'en montrent aucun sur ces événements : rien à reprendre.

**Reste à mesurer** : l'ordre FX d'événement ↔ Pan/Crop (ici : FX **avant** Pan/Crop) ; le
rééchantillonnage « intelligent » (mélange d'images) et le flou de mouvement du bus vidéo ; le
fondu enchaîné vidéo (Vegas compose-t-il A et B sans creux de luminosité ?).

## 8. Feuille de route proposée

L'ordre privilégie ce qui se **sent** à l'usage (la timeline) le plus tôt possible, pour pouvoir
juger le « feeling Vegas » avant d'investir dans le reste.

| Étape | Livrable | Ce qui est prouvé |
|---|---|---|
| 0 — fait | Moteur de référence | Les cinq priorités, le rendu exact. |
| 1 — fait | Paramètres déclaratifs + registre de plug-ins, format `.rveg`, annuler/rétablir, sauvegarde atomique | Un projet est une donnée sûre ; l'interface peut générer les réglages de n'importe quel effet. |
| 2 — fait (v0) | Interface v0 : timeline (déplacer, rogner, `S`, poignées de fondu, Ctrl + glisser = vitesse, chevauchements), aperçu, lecture vidéo + audio | Le « feeling Vegas » se juge en vrai. |
| 3 — fait (v0) | Import de vrais médias (FFmpeg hors processus : vidéos, images, sons) + export MP4/MOV | Monter ses propres rushes. |
| 4 — fait | Outils : Pan/Crop interactif, chaîne FX avec images clés, enveloppes de vélocité, de volume, de balance et d'opacité sur la timeline, navette J/K/L, édition ondulante, lecture audio sans verrou, transitions par glisser-déposer, panneaux ancrables, mixeur | Les cinq priorités utilisables à la souris. |
| 5 — fait | **Colorimétrie** (§ 4.6) : pipeline exact et espaces caméra log / HDR (Log C4, Apple Log, F-Log2…), décodage 10 bits, panneau Couleur (roues, réglages, pipette, courbes), oscilloscopes, avant / après, LUT, animation, corrections secondaires (qualificateur, fenêtres), couches série / parallèle, galerie de références, égalisation de plans, suivi de mouvement des fenêtres, looks prêts à l'emploi, sortie HDR10 PQ / HLG en 10 bits | L'étalonnage complet se fait dans Rustyveg. |
| 6 — fait (v1) | Moteur `wgpu` + portage WGSL, tests GPU = CPU (§ 5.1) : aperçu et export sur la carte, repli processeur | Aperçu et étalonnage 1080p en temps réel (13 ms par image contre 130). |
| 7 — fait (v1) | Calibrage contre Vegas 2026 en boîte noire (§ 7) : courbes, vélocité à l'image près, fondus et fondus enchaînés par défaut, balance sans le +6 dB de Vegas, niveaux | Courbes, fondus et niveaux identiques au ressenti Vegas, sans ses défauts. |
| 8 | Plug-ins CLAP/VST3/OFX hors processus, flux optique, masques | Usages avancés. |

État au 18 décembre 2026 : l'éditeur v0 fonctionne (timeline façon Vegas, aperçu multi-fils avec
qualités Brouillon → Optimale, lecture calée sur l'horloge audio, inspecteur aux réglages générés,
enveloppe de vélocité sur la timeline, Pan/Crop à images clés) et monte de vrais fichiers :
import par FFmpeg (accès à l'image exacte vérifié par des tests, jusqu'à 4 positions de lecture par
fichier, vignettes calculées en arrière-plan), réglage du projet proposé sur le premier média, export
H.264 / HEVC / ProRes en arrière-plan. Mesures sur un clip 1080p à 29,97 im/s (Ryzen 9 9900X) : en
lecture, 11 / 18 / 43 ms par image en qualité ¼ / ½ / pleine ; export à ~50 im/s. Limites connues de
l'import : un saut loin dans une vidéo coûte ~0,5 s en 1080p (relance de FFmpeg et décodage depuis
l'image clé) ; le son est décodé entièrement en mémoire (~23 Mo par minute) ; l'aperçu réduit décode
quand même l'image en pleine taille ; pas encore de décodage matériel ni de proxies. Cadence de
projet libre de 1 à 1000 im/s (Ctrl+K) : un enregistrement à 1000 im/s s'importe, se relit et
s'exporte à l'image près, mais sa **lecture** en temps réel ne suit pas encore (~400 ms par image
d'aperçu en 720p) — FFmpeg décode ce fichier à 1263 im/s, et à 3651 im/s s'il ne garde qu'une image
sur 9 : le goulot est notre pilotage des décodeurs pendant la lecture. Pendant un glisser (tête de lecture,
région, événement, bord, fondu), la timeline défile d'elle-même près des bords, plus vite à mesure
que la souris s'éloigne. Région de rendu tracée sur
la timeline (vide des pistes ou bande du haut, poignées aux deux bouts ; double-clic sur un clip : son
étendue, comme Vegas) : l'export s'y limite à
l'image près (`--de` / `--a` en ligne de commande) et la lecture en boucle la répète ; une fois
tracée ou choisie, la tête de lecture va à son début et la lecture s'arrête à sa fin pour y revenir
(« ▶ » dans la bande), jusqu'à ce qu'on place le curseur ailleurs. Pendant un glisser (événement,
bord, fondu), le projet n'est remplacé que s'il change et l'aperçu affiche la dernière image
terminée, même d'une génération à peine dépassée : il suit le geste. La région de rendu et la
position du curseur sont enregistrées dans le `.rveg` (section `view`, hors historique : Ctrl+Z
ne revient pas sur la région ; une région changée marque le projet comme modifié ;
`rustyveg-render --export film.mp4 --region` exporte la région enregistrée). Les clips vidéo portent leurs icônes Pan/Crop et effets ; les
en-têtes de piste, M (muette), S (solo) et FX. Tous les panneaux sont des onglets ancrables (module
`dock`, sans dépendance : colonnes gauche / droite de groupes empilés, fenêtres flottantes, glisser
un onglet pour le déplacer, disposition enregistrée dans `%APPDATA%\Rustyveg\disposition.txt`).
Par défaut, tous les onglets sont ancrés, rangés par usage (« Sources | réglages du clip ») : à
gauche ce qu'on glisse sur la timeline, médias et effets visibles ensemble ; à droite tout ce qui
règle le clip sélectionné, puis le mixeur et les oscilloscopes. Trois autres dispositions toutes
prêtes (menu Fenêtres, Alt+D puis 1 à 4) ; la largeur des colonnes suit celle de la fenêtre. Un
raccourci de panneau (Alt+Entrée, Alt+3…) fait passer l'onglet devant, puis rend la place à celui
d'avant sans le sortir de son groupe. Les enveloppes de piste (volume, balance,
opacité) se dessinent et s'éditent sur la timeline (`V` / `P` ; P sur une piste vidéo agit sur la
balance de son son). **Navette `J` / `K` / `L`** comme Vegas : avant, arrière, ×1 → ×2 → ×4 → ×8,
ralenti ×¼ avec K maintenu ; le son suit jusqu'à ×2 (aigu ou grave, comme une bande), au-delà la
navette est muette ; l'aperçu prépare les images dans le sens et au rythme de la lecture.
**Aperçu RAM** (Maj+B, comme Vegas, module `preview`) : toutes les images de la région (sinon des
10 s qui suivent le curseur) sont calculées par les fils de rendu, à la qualité de l'aperçu, sur la
même grille que la lecture (une sur 9 à 1000 im/s), et gardées en mémoire ; la lecture les reprend
telles quelles, la région en boucle. Mémoire allouée : la moitié de la mémoire libre
(`GlobalMemoryStatusEx`), entre 256 Mo et 16 Go ; pleine, le passage est raccourci à son début prêt
d'un seul tenant. Le numéro de révision du document (clé de l'aperçu, du runtime et de la sauvegarde
automatique) vient d'un compteur global : deux documents n'en partagent jamais, si bien qu'un
nouveau projet ne montre plus les images de l'ancien. **Glisser depuis l'Explorateur** (module
`file_drop`) : pendant un glisser OLE, Windows n'envoie pas la position de la souris à la fenêtre ;
elle est lue par `GetCursorPos`. Chaque fichier survolé est sondé par FFprobe en arrière-plan
(~0,4 s) et la timeline dessine son fantôme (image, son, durée) là où il sera posé, comme pour un
média glissé du panneau ; un projet neuf propose ensuite de se régler sur le premier média.
**Édition ondulante** (Ctrl+L, fonctions `*_ripple` de `edit`, testées) : supprimer referme le
trou sans rien tirer avant lui, rogner un bord ou déplacer entraîne la suite (le début rogné garde
l'événement en place), poser un média l'insère en coupant ce qui est à cheval ; portée « pistes
concernées » ou « toutes les pistes et repères » ; les enveloppes de piste suivent. **Raccourcis
de Vegas** (modules `keys` et `app::commands`) : une seule table de touches sert au clavier, aux
menus et à l'aide (F1). Quand Vegas utilise une touche pour une fonction que Rustyveg possède, elle
fait la même chose ici ; nos raccourcis propres (Ctrl+I, Ctrl+E, Ctrl+K…) restent sur des touches
sans équivalent. Modificateurs comparés exactement ; touches prises à leur place sur le clavier
(AZERTY : `[` = ^, `]` = $, `\` = *, `` ` `` = ²). egui confond le pavé numérique et les chiffres du
haut : un crochet clavier Windows propre au fil de la fenêtre (`SetWindowsHookExW`, sans
dépendance) note d'où vient chaque chiffre. Couverts : lecture (Espace, Entrée, Échap, Q, pavé 0, Maj+B),
curseur (repères 1–9, Ctrl+← →, points de montage, graduations, Ctrl+G), région (I, O, Retour
arrière = 5 régions précédentes, Ctrl+T), presse-papiers d'événements (Ctrl+X / C / V, Ctrl+Maj+V
en insérant), pavé numérique (déplacer d'une image, d'un pixel, d'une piste) et rognage au clavier
(pavé 7 / 9, `[` / `]`, F3 / F9), pistes (Z / X muette et solo, avec Maj exclusifs, Ctrl+Q, niveau et
balance au clavier, Maj+V / Maj+P), affichage (Ctrl+Maj+C / W / E, hauteurs, ², molette comme
Vegas), fenêtres (Alt+3…9, Ctrl+Alt+1…5, Alt+G, Alt+D puis D). Les fonctions que Vegas a et pas
Rustyveg (Trimmer, prises, enregistrement, slip, pistes de bus, timelines imbriquées…) n'ont pas
de touche. **Fil audio
sans verrou** : un fil de rendu mixe le projet (à la vitesse et dans le sens demandés) et dépose
des tranches de 256 trames dans un anneau de 16 (~85 ms) ; le rappel de la carte son ne fait que
les recopier et jette celles d'avant un saut. L'étape 4 est terminée. **Colorimétrie** (étape 5,
§ 4.6) : panneau Couleur, oscilloscopes, corrections secondaires, couches, galerie de références
et égalisation de plans, suivi de mouvement des fenêtres, looks prêts à l'emploi, sortie HDR10 PQ
/ HLG en 10 bits livrés : l'étape 5 est terminée. **Moteur GPU** (étape 6, § 5.1) : aperçu et export
sur la carte graphique, même image qu'au processeur (tests GPU = CPU), repli automatique ; une image
1080p étalonnée à deux pistes passe de 130 à 13 ms.

Honnêtement : un premier usage quotidien pour des edits simples (étapes 1 à 4) représente des
**mois** de travail à temps plein, pas des semaines. Chaque étape livre quelque chose d'utilisable.

## 9. Juridique et nom

- **Réécriture « propre »** : on reproduit des comportements observables, jamais le code, les DLL,
  les icônes, les préréglages ou les textes de Vegas. Ne pas désassembler Vegas.
- **Le nom** : **Rustyveg**, projets en `.rveg` (choisi le 16 décembre 2026, à la place du nom de
  code CSVEGAS). Il ne reprend pas la marque « VEGAS ». Avant la première publication, une
  recherche d'antériorité (marques, dépôts GitHub, extension `.rveg`) reste prudente.
- **Licence** : MIT ou Apache-2.0 au choix, pour tout le code (décidé le 16 décembre 2026, à la
  première publication). FFmpeg n'est ni lié ni livré : il est lancé à part s'il est installé. Le
  paquet joint `THIRD-PARTY-LICENSES.txt`, les licences des bibliothèques liées.

## 10. Distribution et mises à jour

- **Dépôt** : <https://github.com/synk1337/Rustyveg>, public.
- **Paquet** : `packaging/package.ps1` construit le profil `dist` (sans débogage, LTO léger), puis
  produit dans `target/paquet` :
  - une copie portable (zip) ;
  - un installeur Inno Setup (`packaging/rustyveg.iss`), sans droits d'administrateur, qui
    installe dans `%LOCALAPPDATA%\Programs\Rustyveg`, associe les `.rveg` et propose FFmpeg par
    winget ;
  - `SHA256SUMS.txt`.

  `rustyveg.exe` porte son icône et ses informations de version, compilées par `build.rs` avec le
  `rc.exe` du kit Windows : aucune dépendance de plus.
- **Publier une version** : `packaging/release.ps1 0.2.0`. Le script change la version, lance les
  tests, valide, pose l'étiquette `v0.2.0` et pousse. Le workflow `release.yml` construit alors,
  essaie l'installeur (installation silencieuse, `--version`, désinstallation), puis crée la
  version GitHub avec les notes de `packaging/notes/0.2.0.md`. Seules les préversions
  (`1.0.0-beta.1`) sont marquées « pre-release » ; depuis la 0.2.0, les autres sont des versions
  normales (0.1.0 et 0.1.1 étaient des préversions).
- **Mise à jour automatique** (`rustyveg-app/src/update.rs`) :
  - au démarrage, l'éditeur demande la liste des versions à l'API GitHub, par `curl.exe` (fourni
    avec Windows), donc sans pile réseau ni TLS à embarquer ;
  - s'il en existe une plus récente, un bouton vert l'annonce. « Mettre à jour » télécharge
    l'installeur et compare son SHA-256 à `SHA256SUMS.txt` ;
  - l'installeur est lancé en silence, une fois le projet enregistré et l'éditeur fermé. Il
    rouvre l'éditeur sur le projet (`/OUVRIR=`) ;
  - une copie portable ouvre la page de la version ;
  - la vérification au démarrage se désactive dans le menu Aide, et une version peut être
    ignorée ;
  - seule l'adresse des versions publiées du dépôt est acceptée pour le téléchargement.
- **À faire** :
  - signer l'exécutable et l'installeur (Authenticode), pour que SmartScreen ne les signale plus ;
  - paquets Linux et macOS ;
  - signature des empreintes, pour ne plus dépendre de la seule confiance dans GitHub.
