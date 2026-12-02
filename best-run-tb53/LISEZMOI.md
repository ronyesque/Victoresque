Les DLL (D3D12, FSR 4) et le pack complet sont dans la release GitHub « best-run-tb53 » (Victoresque-best-run-TB53.zip). Dans ce dossier, victory.ini.txt et victory.ini.profil-fixe.txt sont à renommer sans .txt (règle du dépôt : pas d'extension .ini).

MEILLEURE RUN MESURÉE — TB53 + cache de tables coupé (2026-12-02)
=================================================================

Résultat mesuré (run 20261202-120239, temps dans le monde) :
  15,41 FPS natifs, image médiane 58 ms, p99 174 ms, 1 gel >= 1 s.
Machine : Ryzen 5 5500, RX 9060 8 Go, 16 Go de RAM, Windows 11.

CE QUE CONTIENT CE PACK
-----------------------
- VIctory.ps1, VIctory Launcher.cmd : le lanceur.
- victory.ini : les réglages de la meilleure run, Extra compris :
    VICTORY_WINDOW_KB=512;VICTORY_WINDOW_TAILS=1;VICTORY_SCRATCH_SPARE_MB=512;
    VICTORY_LIST_IDLE_MOST=2048;VICTORY_CARD_WINDOW_IDLE_MS=30000;VICTORY_TABLE_CACHE=0
- victory.ini.profil-fixe : le profil de référence (FG = FSR 4 FG RX 9000). Ne pas le modifier.
- D3D12\D3D12Core.dll : le runtime Agility D3D12.
- fidelityfx\ : les DLL AMD FSR 4 (upscaler et frame generation).
- Aucune sauvegarde du jeu (le jeu crée data\ au premier lancement).
- README.md, COMMANDES_FR.md, LICENSE, THIRD-PARTY.md, version.txt.

CE QUI N'EST PAS DANS LE PACK (à ajouter)
-----------------------------------------
1. victory.exe : la version TB53.
   Source : builds\TB53_heap_textures\victory.exe
   SHA-256 : 57843AE6858A3967FA29C0B9219016B85EEF19E6030203468CB8CAB2CA2F3BC3
   Le placer à la racine de ce dossier, à côté de VIctory.ps1.
2. Les fichiers du jeu : chemin GameDir dans victory.ini (actuellement C:\Final work\victory game).
   Si le jeu est ailleurs, corriger GameDir.
3. Optionnel : le dossier cache\ (environ 1,3 Go : shaders et pipelines déjà compilés).
   Sans lui, le lanceur recompile tout au premier démarrage (« Preparing shaders »), ce qui est long.
   Pour démarrer vite, copier VIctory-AMD-v2026.11.30.2\cache à la racine de ce dossier.

LANCER
------
Double-cliquer sur « VIctory Launcher.cmd ». Ou, sans interface :
  powershell -NoProfile -ExecutionPolicy Bypass -File .\VIctory.ps1 -NoGui

À NE PAS FAIRE
--------------
- Ne pas enlever VICTORY_TABLE_CACHE=0 : le cache de tables coûte environ 2 FPS.
- Ne pas mettre VICTORY_FETCH_CHECK=0 : c'est une protection contre des données corrompues.
- Ne pas compiler pendant que le jeu tourne.
