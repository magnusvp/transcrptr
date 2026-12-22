# Plan: noggrannare modell, bättre talaridentifiering och gallring av ljud

Branch: `feature/sparnoggrannhet-och-gallring` (från `main`, v2.4.4, commit b221d79).
Status (2026-12-21):
- Klart: CI-tester, lokal byggmiljö (scripts/setup-dev.ps1, scripts/dev-env.ps1), Vulkan som Cargo-feature.
- PR0 (synkfel) avskriven: mätning gav mic 60,70 s, systemljud 60,67 s, väggklocka 61,0 s; tystnad skrivs som nollor.
  Tidsankare flyttas till PR3. Mätkoden (TRANSKRIBERA_KEEP_TRACKS) finns på branch fix/synk-spar.
- PR2 delvis klar (fix/gpu-auto-och-avbryt, i main): auto väljer separat grafikkort via ggml:s enhetsregister
  (på XPS 16 var index 0 = Intel Arc), Avbryt fungerar mitt i en del (egen abort-callback; whisper-rs 0.16:s
  set_abort_callback_safe är trasig). Kvar: lista med grafikkort i gränssnittet i stället för rått index.
- PR1 + PR2 klara (feature/modellval-och-gpu-lista, i main): "Mest noggrann" (KB-whisper Large q5_0) visas
  vid separat grafikkort med >= 4000 MB eget minne; modellen som passar datorn märks "rekommenderas för din
  dator"; GPU-index ersatt av lista med grafikkortens namn. Testat på XPS 16 (RTX 4070): fungerar;
  Noggrann (medium) ca 2x snabbare än Mest noggrann (large).
- PR4 klar (feature/gallring, i main): ny standardmapp i %LOCALAPPDATA%, gallring av transkriberade inspelningar.
- Bibliotek klart (feature/bibliotek, i main): sidolista, transkript.json och meta.json per inspelning,
  titel/grupp, radera bara ljud, import kopierar in filen, separat gallring av ljud och text.
- Nästa, i ordning: (1) manuell rättning av talare i transkriptet, (2) PR3 separata spår,
  (3) röstprofiler (biometri: samtycke för andra än användaren själv).
- Övrigt kvar: issue till whisper-rs om set_abort_callback_safe, säkerhetsrapport om minisign.key.

## Mål

1. Kunna välja KB-whisper **Large** (och ordagrann variant) i Inställningar → Modell.
2. Appen **föreslår modell** utifrån hårdvaran (diskret GPU + VRAM).
3. Whisper körs på **rätt grafikkort** på hybriddatorer (Intel/Arc + NVIDIA).
4. **Separata spår** (mic vs systemljud) används för talaridentifiering i stället för att kastas.
5. **Gallring**: ljud sparas i en dedikerad mapp och raderas automatiskt efter en vald tid.

Föreslås upstream som **fyra separata PR:er** (lättare att granska, kan accepteras var för sig):
PR1 modellval + hårdvaruförslag, PR2 GPU-val, PR3 separata spår/talare, PR4 gallring.
`origin` pekar på mrswedish/transcrptr — vi behöver en **fork** att pusha till.

---

## PR0 — Synkfel i dagens mixning (buggfix, föregår PR3)

**Fynd**: `mix_to_wav_streaming` summerar spåren sample för sample från index 0. Spåren saknar tidsankare:
- `mic.wav` börjar vid första AudioWorklet-chunken från WebView2; loopback-trådarna startar separat → **startoffset**.
- Loopback-trådarna skriver bara när `wait_for_buffer` ger data (`audio.rs` ~rad 355). WASAPI-loopback levererar
  normalt **inga paket när inget ljud spelas upp** → tystnad i systemljudet blir inte tystnad i filen utan försvinner,
  och allt efter glappet hamnar **för tidigt** relativt mic. (Troligen orsaken till rådet i README att "se till att ljud
  spelas innan du trycker Spela in".)
- Olika ljudenheter har olika klockor → liten drift (storleksordning 0,1 s/h, inte verifierat).

**Fix**: hämta `u64QPCPosition` från `GetBuffer` (sista argumenten är i dag `None`) och mic-chunkens tidpunkt;
fyll glapp med nollor så att varje spår följer väggklockan från en gemensam start-QPC.
Ren hjälpfunktion `pad_to_timeline(prev_end_qpc, packet_qpc, rate)` med enhetstester.

**Verifiera först**: 60 s inspelning med systemljud bara 0–20 s och 40–60 s, prata i mic hela tiden;
jämför längderna på `lb_console.wav` och `mic.wav` (behåll råspåren via en tillfällig debug-flagga).

## PR1 — Modellval och hårdvaruförslag

**Läge i koden**
- `models.rs::get_model_info` stöder redan `kb-whisper-{medium|large}` × `{standard|strict}` × `q5_0|full`.
  Lokala filnamn: `ggml-model-large-kb-q5_0.bin`, `ggml-model-large-kb-strict-q5_0.bin` osv.
- `get_available_models` listar redan large/strict om filen finns.
- Begränsningen sitter enbart i frontend: `main.js` `MODEL_CHOICES` (rad ~793) och `choiceMatches`
  (medium kräver q5_0 + standard; allt annat hamnar under "Äldre modeller"). `modelSizeMb` (rad ~1144) saknar large.
- `crashguard.rs::get_gpu_info` räknar redan upp grafikkort via DXGI (namn, tillverkare), men inte VRAM.

**Ändringar**
- `main.js`: lägg till val **"Mest noggrann" = KB-whisper Large q5_0** och en kryssruta/val
  "Ordagrann (strict)" som gäller Whisper-KB-valen. Uppdatera `choiceMatches`, `modelSizeMb`, texter.
- `crashguard.rs`: utöka `GpuInfo` med `dedicated_vram_mb` per adapter (`DXGI_ADAPTER_DESC1.DedicatedVideoMemory`)
  och `has_discrete` (NVIDIA 0x10DE / AMD 0x1002 med ≥ 2 GB dedikerat).
- Ny ren funktion `recommend_model(gpu: &GpuInfo, ram_gb, cpus) -> &str` (enhetstestbar):
  - diskret GPU ≥ 4 GB VRAM → `large` (q5_0)
  - diskret GPU ≥ 2 GB eller stark CPU → `medium`
  - annars → `pianissimo`
- UI: märk rekommenderat val med "Rekommenderas för din dator" + en rad om varför. **Byt aldrig modell automatiskt**
  — bara förslag (nedladdning ~1 GB ska vara ett aktivt val).
- `README.md`/`TEKNISK-DOKUMENTATION.md`: tabellen över modeller.

**Risker/öppna frågor**
- Maintainern tog bort large och ordagrann i v2.2.6 (commit e1e88e3) som en **förenkling av gränssnittet** (9 varianter → 3 val),
  med motiveringen att large "tar betydligt längre tid". Alltså inte krascher. PR:en bör respektera förenklingen:
  visa "Mest noggrann" **bara när hårdvaran klarar den** (diskret GPU), och lägg ordagrann under Avancerat.
- VRAM-gränserna är gissningar; large q5_0 är ~1,1 GB vikter + KV-cache. Mät på RTX 4070 och en svagare dator.

**Test**: enhetstester för `recommend_model`; manuellt `whisper_e2e` med large.

## PR2 — Rätt grafikkort på hybriddatorer

**Läge**: `whisper.rs::load_context` använder `gpu_device.unwrap_or(0)`. Användaren kan sätta index 0–7 manuellt
(`gpuDeviceIndex`), men "auto" = 0. På en XPS 16 kan Vulkan-enhet 0 vara den integrerade.

**Steg 0a**: lista Vulkan-enheterna på Windows: `vulkaninfo --summary` (följer med Vulkan SDK) visar
index, namn, tillverkare, typ (INTEGRATED/DISCRETE) — det är den ordningen whisper.cpp använder.
Prova sedan `gpuDeviceIndex` 0 och 1 i Inställningar → Avancerat och jämför tid i loggen.

**Steg 0b**: kör en transkribering med Whisper och läs `transcrptr.log` + ggml:s stderr — vilken enhet initieras?
Om rätt kort redan väljs → släpp PR2.

**Ändringar** (om problemet finns)
- Vid "auto": räkna upp **Vulkan**-enheter (inte DXGI — ordningen skiljer sig) via ggml:s backend-API
  (`ggml_backend_vk_get_device_count/description` eller `ggml_backend_dev_*` om whisper-rs exponerar det;
  annars en liten `vulkan`-uppräkning med `ash`). Välj första diskreta enheten.
- Ersätt fältet för rått index med en **lista över Vulkan-enheter**: index, namn, tillverkare, typ, VRAM
  (från `VkPhysicalDeviceMemoryProperties`, heap med DEVICE_LOCAL). "Auto" = första diskreta.
- Samma lista matar modellförslaget i PR1 (VRAM), så PR1 och PR2 delar uppräkningen —
  ev. slå ihop till en PR eller låt PR2 komma först.

**Risk**: whisper-rs 0.16 kanske inte exponerar uppräkningen → kräver FFI eller extra beroende. Uppskattning osäker.

## PR3 — Separata spår för talaridentifiering

**Läge**
- `audio.rs::stop_recording` finaliserar `mic.wav`, `lb_console.wav`, `lb_comms.wav`, mixar till `recording.wav`
  (`mix_to_wav_streaming`); råspåren raderas därefter.
- `lib.rs::transcribe_file` → `diarization::identify(dir, file_path, …)` kör speakrs på **den mixade** filen.
- `session.rs::plan_session` behandlar råspår som "avbruten inspelning" → måste ändras om råspår ska finnas kvar normalt.

**Beslut (Magnus 2026-12-17)**: transkribera spåren **var för sig** och lägg ihop texten på en gemensam tidslinje.

**Design**
- Ny inställning `keepTracks` (standard av). Vid stopp: mixa som nu, men spara också
  `mic.wav` och `remote.wav` (= console+comms mixat) i en undermapp `spar/`, så `plan_session` inte tolkar dem som krasch.
- När spåren finns:
  1. **Tidsankare**: spara starttid (QueryPerformanceCounter) för första samplet i varje spår i `spar/tracks.json`.
     Mic kommer via WebView2/AudioWorklet och loopback via WASAPI — de startar inte samtidigt. Offset läggs på segmenttiderna.
     Kontrollera även klockdrift över 1 h (jämför spårlängder mot väggklocka); korrigera linjärt om > ~100 ms.
  2. Transkribera `mic.wav` → alla segment får talare **"Jag"**.
  3. Transkribera `remote.wav` och kör speakrs **bara på det** → Talare 1..N.
  4. **Eko-filter**: släng mic-segment vars text i hög grad (t.ex. > 70 % ordöverlapp) finns i ett samtidigt
     remote-segment, eller där remote-energin dominerar. Behövs när man kör högtalare i stället för headset.
  5. **Sammanfogning**: sortera alla segment på starttid; överlappande segment behålls båda (äkta samtidigt tal),
     och visas i ordning. Ren funktion `merge_tracks(mic, remote, offset) -> Vec<TranscriptSegment>`, enhetstestad.
  6. Exporterad `recording.wav` (mixen) behålls för uppspelning — tidslinjen i spelaren gäller mixen,
     så offset måste vara relativt mixens start.
- Kostnad: två transkriberingar (~2× tid, men tystnad i varje spår går fort med VAD/no_speech).
- Utan spår: dagens beteende oförändrat.

**Risker**
- **Eko/överhörning**: med högtalare i stället för headset hörs fjärrdeltagarna i mic → energijämförelsen blir osäker.
  Mät; ev. kräv headset eller visa varning.
- Mic och loopback kan glida isär i tid (olika klockor, JS-AudioWorklet vs WASAPI). Kontrollera offset över en timmes inspelning.
- Lagringen dubbleras (~2× 115 MB/h) → koppla till gallringen i PR4.

**Test**: enhetstest för energitilldelning med syntetiska spår; e2e på en riktig Teams-inspelning med headset resp. högtalare.

## PR4 — Dedikerad ljudmapp och gallring

**Läge**
- Standardmapp = bredvid exe (portable → ofta `Downloads`). Fallback `%LOCALAPPDATA%\…\Transkribera-Inspelningar`.
- Ingen automatisk radering. Råspår efter krasch ligger kvar för alltid. `delete_recording`, `delete_all_recordings`
  och `validate_recording_path` finns redan och kan återanvändas.

**Ändringar**
- Ny standardmapp för **nya** installationer: `%LOCALAPPDATA%\com.patriksvensk.transcrptr\Inspelningar\`
  (per användare, inte synkad, inte Downloads). Befintlig `recordingDir` respekteras — ingen tyst flytt.
- Inställning **"Radera ljud automatiskt"**: Aldrig / 1 / 7 / 30 dagar (förslag: 7 som standard för nya användare
  — diskutera med maintainern, ändrat standardbeteende är känsligt).
  - Åldern räknas från sessionsmappens tidsstämpel i namnet (`parse_session_name`), inte mtime.
  - Körs vid programstart och en gång per dygn; bara mappar som `is_session_folder` godkänner, via `validate_recording_path`.
  - **Otranskriberade** inspelningar: varna i stället för att radera tyst (markörfil `transkriberad` skrivs efter lyckad transkribering).
    Alternativt separat, längre gräns.
  - Avbrutna inspelningar (råspår) omfattas också.
- Valfritt: "Radera ljudet direkt efter transkribering" (kryssruta) — strängaste läget.
- Logga bara antal och total storlek som raderats (inga mappnamn — de kan avslöja mötesinnehåll, se §7 i tekn. dok).
- Dokumentera i `PRIVACY.md` och `TEKNISK-DOKUMENTATION.md` §10.

**Medvetet utanför scope**: kryptering av ljudfiler. Disk-kryptering (BitLocker) och per-användar-ACL på
`%LOCALAPPDATA%` ger rimligt skydd; egen kryptering kräver nyckelhantering och komplicerar återställning.

**Test**: enhetstester för vilka mappar som väljs ut (ålder, markör, felaktiga namn, sökvägar utanför basen).

---

## Säkerhetsfynd

Hanteras privat med upphovspersonen (inte i detta dokument eller i publika PR:er).

## Bygg- och testmiljö (Windows)

**Förslag, egen liten PR (före övriga)**: Cargo-feature `gpu` (på som standard) som styr whisper-rs `vulkan`,
så att `cargo test --no-default-features` går utan Vulkan SDK; plus `cargo test`-steg i `build-windows.yml`
och `rust-toolchain.toml` (dokumentationen listar olåst toolchain som känd brist).
MSVC Build Tools behövs alltid (länkare + whisper.cpp är C++).


Node 20+, Rust ≥ 1.89 (msvc), VS Build Tools C++, CMake, Ninja, Vulkan SDK 1.4.309.0, långa sökvägar.
`npm install && npm run build:css && npm run tauri build -- --features embedded-ort`
(Pianissimo kräver `onnxruntime.dll` 1.24.2 i `src-tauri\embedded\`.)

## Ordning

0. Verifiera synkfelet (PR0) — påverkar dagens mix och är förutsättning för PR3.
1. Steg 0 för PR2 (logg) + mät large vs medium på 2–3 egna inspelningar (rätta 2 min för hand, räkna fel).
2. PR4 (gallring) — minst kontroversiell, störst säkerhetsvärde.
3. PR1 (modellval) — large visas bara på datorer med diskret GPU, i linje med maintainerns förenkling.
4. PR3 (spår) — störst, mest osäker; prototyp först.
5. PR2 bara om steg 0 visar fel kort.
