# Quadro – utility hub per Windows

App nativa in **Rust + Slint** (renderer software, niente WebView/GPU context): gestione audio, risorse di sistema, assistente AI con chiave personale (BYOK), Scratchpad globale e launcher con ricerca file stile Everything.

## Build

Requisiti: Rust stabile (edizione 2024), Windows 10/11 x64.

```powershell
cargo build --release
# eseguibile: target\release\quadro.exe
```

Cross-compilazione da Linux (verificata): `rustup target add x86_64-pc-windows-gnu`, `apt install gcc-mingw-w64-x86-64`, poi `cargo build --release --target x86_64-pc-windows-gnu`.

`build.rs` incorpora nell'eseguibile l'icona (`.ico` da 16 a 256 px) e le informazioni di versione: serve `rc.exe` (Windows SDK, toolchain MSVC) o `windres` (MinGW).

Argomenti: `--tray` avvia nascosto nell'area di notifica; `--restart` è usato internamente dopo l'elevazione e dopo un aggiornamento.

Test: `cargo test` esegue gli unit test; `cargo test -- --include-ignored` (terminale amministratore) aggiunge quelli che leggono la MFT, seguono il journal USN e scrivono una credenziale di prova.

## CI e release (GitHub Actions)

`.github/workflows/ci.yml` parte solo su eventi, **nessun job pianificato**:

| Evento | Cosa fa |
|---|---|
| push su `main`, pull request, avvio manuale | clippy (`-D warnings`), test completi su `windows-latest` (amministratore: MFT, USN, credenziali), build release, artefatto `quadro.exe` per 14 giorni |
| ogni evento, in parallelo | `cargo deny check` con `deny.toml`: vulnerabilità note (RustSec), crate ritirati (yanked), licenze ammesse, sorgenti solo da crates.io. Il binario di cargo-deny è scaricato in versione fissa e verificato con SHA-256 |
| push di un tag `vX.Y.Z` | come sopra (la release parte solo se build, test e controllo dipendenze passano), poi verifica che il tag coincida con `version` in `Cargo.toml` e pubblica la release con `quadro-vX.Y.Z-windows-x64.exe` e `SHA256SUMS.txt` (note generate dai commit; i tag con `-`, es. `v1.0.0-rc.1`, diventano pre-release) |

Per pubblicare una versione: aggiorna `version` in `Cargo.toml`, fai commit e poi `git tag v0.2.0 && git push origin main v0.2.0`.

Sicurezza della pipeline: solo action ufficiali `actions/*` fissate allo SHA del commit, token in sola lettura (scrittura solo nel job di release), `persist-credentials: false`, `Cargo.lock` vincolante (`--locked`), toolchain Rust fissata.

La CI imposta `QUADRO_UPDATE_REPO` (= `owner/repository` di GitHub): solo queste build sanno dove cercare gli aggiornamenti. Le build locali hanno il controllo disattivato.

## Funzioni

| Area | Implementazione |
|---|---|
| Audio | WASAPI: dispositivo predefinito (IPolicyConfig), volume generale, mixer per app (sessioni raggruppate per processo), profili audio con scorciatoia globale |
| Risorse | CPU (`GetSystemTimes`), RAM, disco, GPU e VRAM (PDH `GPU Engine` / `GPU Adapter Memory` + DXGI), temperatura GPU (NVIDIA e AMD), processi raggruppati per eseguibile, "Termina" con conferma e lista di processi protetti |
| AI (BYOK) | Anthropic, OpenAI, Mistral, Ollama locale. Streaming, elenco modelli letto dal provider, chiavi in **Gestione credenziali di Windows**, TLS di sistema (SChannel), solo HTTPS (HTTP solo verso localhost) |
| Scratchpad | `Alt+Shift+Spazio`: Appunti (file del giorno), Snippet, Calcoli (espressioni, variabili, percentuali, conversioni `16 GB in MB`, `100 C in F`), anteprima Markdown (`Ctrl+P`), fissa in primo piano |
| Widget | Pannello compatto che compare avvicinando il mouse al bordo scelto (schermo e lato configurabili): risorse con grafici, dispositivo e volumi audio, processi più pesanti, scorciatoie a launcher, Scratchpad, AI e blocco del PC. Anche dal menu dell'area di notifica |
| Launcher | `Alt+Spazio`: giochi Steam/Epic/GOG, app del menu Start, file e cartelle, comandi, `Tab` per chiedere all'AI. Filtri: `ext:pdf;docx`, `dir:`, `file:`, wildcard `*.md`, frasi tra virgolette |

| Aggiornamenti | Dalle release GitHub, solo con consenso: controllo all'avvio (disattivato di default) o "Controlla ora"; download verificato con SHA-256 prima di sostituire l'eseguibile |

## Profili audio

- **Audio → Profili audio**: "Salva configurazione attuale" memorizza dispositivo di uscita, volume generale, muto e volume di ogni app aperta (per nome dell'eseguibile, quindi vale anche ai riavvii). Con lo stesso nome il profilo si aggiorna.
- **Scorciatoia globale** (predefinita `Ctrl+Alt+F11`, modificabile o disattivabile nelle Impostazioni): passa al profilo successivo, saltando quelli il cui dispositivo non è collegato. Un avviso in basso al centro mostra il profilo applicato senza togliere il focus all'app in uso; sopra le app a schermo intero non compare.
- Il dispositivo si cerca per ID e, se l'ID è cambiato (driver aggiornato), per nome. Il dispositivo diventa predefinito per tutti i ruoli (console, multimedia, comunicazioni).
- Windows sposta le app sul nuovo dispositivo con qualche centinaio di millisecondi di ritardo: i volumi delle app vengono riapplicati per 2 secondi, poi il thread audio torna a dormire.

## Temperatura della GPU

- **NVIDIA**: NVML (`nvml.dll` installata dal driver). **AMD**: ADL (`atiadlxx.dll`), sensori PMLog su RDNA e Vega 20, OverdriveN sulle schede precedenti.
- Si legge la GPU principale (quella con più VRAM dedicata), riconosciuta tramite l'ID PCI.
- Le DLL si caricano solo da System32 (mai dalla cartella corrente o dal PATH) e solo mentre il campionamento è attivo; vengono scaricate quando dashboard e widget si chiudono.
- Le GPU Intel non offrono un'interfaccia pubblica equivalente: per loro la temperatura non compare.

## Aggiornamenti

- **Nessuna richiesta di rete senza consenso**: il controllo all'avvio è disattivato di default e si attiva in **Impostazioni → Aggiornamenti e informazioni**. Se attivo, 20 secondi dopo l'avvio una sola richiesta a `api.github.com` (dati inviati: indirizzo IP e user agent `Quadro/<versione>`). "Controlla ora" funziona anche con il controllo automatico spento.
- Con una nuova versione compaiono "Installa e riavvia" nelle Impostazioni e una voce in cima al menu dell'area di notifica: nessuna finestra che interrompe.
- **Verifiche prima di sostituire l'eseguibile**:
  - tag `vX.Y.Z` e URL che puntano solo alle release dello stesso repository, sempre su HTTPS (anche nei redirect);
  - dimensione attesa e limite di 128 MB;
  - SHA-256 calcolato con le API crittografiche di Windows (CNG), confrontato con `SHA256SUMS.txt` della release e, se presente, con il digest calcolato da GitHub;
  - intestazione `MZ` dell'eseguibile.
- **Installazione**: il nuovo file viene scritto accanto al vecchio; il vecchio diventa `quadro.exe.old` (eliminato all'avvio successivo) e in caso di errore si torna indietro. Se la cartella non è scrivibile (es. `Program Files` senza admin) l'errore indica di scaricare la versione dalla pagina della release.
- **Limite**: senza firma del codice, SHA-256 garantisce che il file scaricato sia quello pubblicato nella release, non chi l'ha pubblicata. Chi controlla il repository o il token di release può pubblicare una versione malevola con checksum coerente. Per l'autenticità serve un certificato di firma del codice (Authenticode).
- Il controllo richiede che le release del repository siano pubbliche (l'API non autenticata non vede i repository privati).

## Ricerca file stile Everything

- **Con privilegi di amministratore**: legge la MFT NTFS di ogni disco fisso (`FSCTL_ENUM_USN_DATA`) e segue il journal USN (`FSCTL_READ_USN_JOURNAL`) in tempo reale. Il thread dorme nel kernel e si sveglia **solo** su creazioni, eliminazioni e rinomini (le scritture di dati non lo svegliano), al massimo una volta al secondo.
- **Senza privilegi**: scansione in sola lettura del profilo utente (esclusi `AppData`, `node_modules`, `.git`…) e del menu Start, ripetuta solo se l'indice ha più di 10 minuti quando apri il launcher.
- Struttura compatta in RAM: 12 byte per voce + arena dei nomi UTF-8 (circa 35–40 MB per 1 milione di file); ricerca parallela su 4 thread, circa 15 ms per query su 1 M di voci.
- Dalle Impostazioni: "Riavvia come amministratore". Con Quadro elevato, "Avvia con Windows" crea un'attività pianificata con privilegi elevati (la chiave `Run` non può avviare app elevate).
- Sicurezza: se Quadro è elevato, file e giochi vengono aperti tramite `explorer.exe`, quindi i programmi avviati **non** ereditano i privilegi di amministratore.
- **Limite attuale**: la scansione della MFT (`FSCTL_ENUM_USN_DATA`) restituisce un solo nome per file, quindi un file con più hard link compare con uno solo dei suoi percorsi. Il caso più visibile sono molti file di sistema di `System32` (es. `kernel32.dll`), che sono hard link verso `WinSxS` e risultano solo lì. Everything legge la MFT grezza e mostra tutti i nomi.

## Widget dal bordo dello schermo

- **Impostazioni → Widget dal bordo dello schermo**: schermo (anche "principale automatico", utile con portatile e dock), lato (sinistra, destra, alto, basso), ritardo di apertura (0–800 ms, predefinito 300 ms), pulsante "Prova ora". Gli avvisi segnalano i lati che confinano con un altro schermo (il cursore li attraversa) o con la barra delle applicazioni.
- **Costo a riposo zero**: una striscia invisibile di 1 px sul lato scelto e un thread fermo in `GetMessage`. Niente hook globali del mouse, che con un mouse da 1000 Hz sveglierebbero il processo 1000 volte al secondo, e niente polling.
- Al primo contatto la striscia sparisce: i clic successivi arrivano alla finestra sottostante (barre di scorrimento, pulsanti). Un timer da 25 ms misura la sosta solo finché il cursore resta sul bordo.
- **Non si apre**:
  - negli angoli (pulsante Chiudi, Start, angoli attivi);
  - durante un trascinamento (Aero Snap, barre di scorrimento);
  - se sullo stesso schermo c'è un'app a schermo intero (giochi, video, presentazioni). Si può quindi giocare su uno schermo e tenere il widget sull'altro.
- **Comportamento**: il widget non ruba mai il focus all'app in uso. Si chiude da solo quando il mouse esce; il pin lo tiene aperto. Mentre è visibile campiona risorse e audio come la dashboard, e si ferma quando si chiude.

## Risparmio di risorse e SSD

- **Nessun indice su disco**: l'indice vive solo in RAM e si ricostruisce all'avvio (lettura MFT: pochi secondi).
- Le uniche scritture sono:
  - `%APPDATA%\Quadro\config.json`, solo se il contenuto cambia: al salvataggio delle impostazioni, di un profilo audio o della scelta sugli aggiornamenti, e alla chiusura;
  - l'eseguibile, solo quando installi un aggiornamento;
  - i file `.md` dello Scratchpad, dopo 5 s di inattività, alla chiusura della finestra o al cambio scheda, e solo se modificati (un buffer vuoto non crea file);
  - la chiave API in Gestione credenziali, solo al salvataggio.
- Nessun log su disco, nessuna cache, cronologia AI solo in memoria.
- Con dashboard e widget nascosti (o dashboard ridotta a icona) il campionamento si ferma: thread in `park`, query PDH e buffer rilasciati, polling audio sospeso.
- Processi letti con una sola chiamata `NtQuerySystemInformation` al secondo: nessun handle aperto verso altri processi e dati completi anche senza admin (servizi di sistema inclusi). La memoria mostrata è il working set privato, come in Gestione attività.
- I giochi e le app si rileggono all'avvio e poi solo se sono passati più di 10 minuti all'apertura del launcher.

## Note

- `Alt+Spazio` sostituisce il menu di sistema della finestra attiva; puoi cambiare le scorciatoie nelle Impostazioni (es. `Ctrl+Alt+K`, `Win+F2`).
- Il modello AI predefinito è `claude-haiku-5-5` con effort `low`. Si cambia dalla pagina Assistente AI ("Aggiorna elenco modelli" legge gli ID reali dal provider). Per Opus/Sonnet 5.5 è attivo il fallback lato server sui rifiuti.
- Con "Includi stato del sistema" (disattivato di default) vengono inviati al provider l'utilizzo di CPU, RAM e GPU e i nomi dei processi più pesanti.
- Un secondo avvio mentre Quadro è già attivo termina subito: l'istanza in esecuzione resta nell'area di notifica (clic sinistro sull'icona per aprirla).
- **Icona**: disegnata nel codice (`src/icon.rs`, griglia 2×2 su quadrato arrotondato). `build.rs` la usa per il file `.ico` dell'eseguibile; l'icona dell'area di notifica è disegnata all'avvio alla dimensione esatta per i DPI, nel colore di accento scelto.

## Licenze

- Slint è usato con la licenza **Royalty-free 2.0**, che richiede l'attribuzione: il riquadro "Made with Slint" (`AboutSlint`) è in **Impostazioni → Aggiornamenti e informazioni**. Non rimuoverlo.
- `deny.toml` elenca le licenze ammesse per tutte le dipendenze (MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, BSL-1.0, CDLA-Permissive-2.0 e la licenza Slint): una dipendenza con licenza diversa fa fallire la CI.
