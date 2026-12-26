# 개발 노트

README 「개발」 의 요약에 안 들어간 자세한 것 — 시험 · 수동 점검 · README 스크린샷 · 릴리스 · 업데이트 · 아이콘 · 함정.
기능 설명은 `FEATURES.md`, 설계는 `DESIGN.md`, 화면 용어는 `TERMS.md` 한 곳에서 정한다.

셸 연동이 Windows API 라 빌드 · 실행 · 앱 시험은 Windows 에서 한다. 셸에 기대지 않는 크레이트(`fd-core` · `fd-index` · `fd-content`)는 다른 OS 에도 컴파일되어 시험의 대부분이 돈다 (`fd-shell` · `fd-indexd` 는 Windows 모듈만 있어 다른 OS 에서는 시험이 없다).

## 실행

```
cd apps/desktop
bun install
bun tauri dev                  # 개발 (화면 고치면 바로 반영)
bun tauri build --no-bundle    # 실행 파일: target/release/filedesk.exe (기존 셸 등록과 호환)
# 표시명은 ray. 앱 ID, 설정 키, 서비스·스킬 이름은 filedesk 유지. 업데이트 저장소는 deckoparty/ray.
```

## 시험

- GitHub Actions(`.github/workflows/release.yml`)가 PR · main 에서 `bun run build`(tsc · vite build) 와 `cargo test --workspace` 를 Windows 에서 돌린다. Tauri 가 컴파일할 때 화면 빌드 결과(dist)를 읽으므로 화면을 먼저 빌드한다.
- 앱 시험 (배포판을 띄워 WebView2 디버깅 포트로 조작 · 캡처): `node apps/desktop/e2e/smoke.mjs [캡처 폴더]` · 앱 안 보기(md · txt · 그림) `node apps/desktop/e2e/viewer.mjs` — 셸 메뉴 · 앱 밖 끌기는 사람이 본다 (릴리스 전 목록: `apps/desktop/e2e/manual-check.md`).
- 큰 폴더 성능: `node apps/desktop/e2e/perf.mjs [파일 수=20000]` — 켜고 첫 줄까지 · End 키 · 스크롤 프레임 · JS 힙을 잰다.
- 디자인 점검 캡처: `node apps/desktop/e2e/theme-shots.mjs [캡처 폴더]` — 주요 화면을 밝게 · 어둡게로 한 장씩 찍는다. 판정은 사람이 본다.
- 검색 변경 시 `apps/desktop`에서 `bun test e2e/search-plan.test.ts`, 루트에서 `cargo test -p fd-index -p fd-content`와 `cargo test -p fd-core query::tests`를 실행한다. Mac에 Windows SDK와 cargo-xwin이 준비돼 있으면 화면 빌드 뒤 `cargo xwin check --locked --workspace --tests --target x86_64-pc-windows-msvc`로 Windows 코드까지 검사한다. Windows 실행 시험을 대신하지는 않는다.
- `cargo run --release --locked -p fd-index --example index_cost`는 합성 항목 50만 개로 이름 검색 첫 실행·반복 중앙값, 전체·100건 증분 저장량과 시간을 측정한다. 실제 드라이브 훑기·본문 추출·IPC는 포함하지 않는다.
- Windows 가 아닌 곳에서: 화면 빌드(`bun run build`)는 된다. `cargo test` 는 `fd-cli` 가 셸 모듈(`cfg(windows)`)에 걸려 컴파일되지 않고, `fd-core` 에 Windows 경로(`\`)를 가정한 시험이 몇 개 있어 실패한다 — 시험의 판정은 Actions 의 Windows 로 본다.

## README 스크린샷

`node apps/desktop/scripts/screenshots/capture.mjs [출력 폴더=docs]` — `docs/screenshot-light.png` · `docs/screenshot-dark.png` 를 찍는다. Windows 빌드 · 실행 없이 macOS · Linux 에서도 된다.

- `scripts/screenshots/vite.config.ts` 가 Vite 개발 서버를 5181 에 띄우며 `@tauri-apps/*`(invoke · 창 · 이벤트 · 업데이터)를 `tauri-mock.ts` 로 바꾼다. 화면 코드(`src/`)는 손대지 않는다.
- `tauri-mock.ts` 의 **합성 데이터**(폴더 · 파일 · 메모 · 색 표시)가 화면에 보인다 — 실제 디스크를 읽지 않는다. 셸 아이콘(`http://fdicon.localhost`)은 브라우저에서 가져올 수 없어 설정의 아이콘 모양을 ray 그림으로 두었다.
- Playwright(`playwright-core`)로 1280×800 · 2배율 창을 찍는다. playwright-core 가 브라우저를 못 찾으면 `SHOTS_BROWSER=<chromium 실행 파일>` 로 가리킨다.

## 릴리스 · 업데이트 (docket 과 같은 틀)

`tauri.conf.json`, `apps/desktop/package.json`, 루트 `Cargo.toml`의 버전과 `Cargo.lock`을 함께 올리고 `CHANGELOG.md` 에 `## <판>` 구획을 쓴 뒤 `v<판>` 태그를 밀면
GitHub Actions(`.github/workflows/release.yml`)가 서명한 설치 파일(NSIS) · `latest.json` 을 릴리스에 올린다. 설치된 앱은 켤 때 · 한 시간마다 그것을 보고
새 판이 있으면 묻지 않고 받아 설치한다 (설치기가 앱을 끄고 새 판을 다시 켠다 · 탭은 돌아온다. 설치 파일 없이 켠 exe 는 알리기만 한다). 서명 키는 `~/.tauri/filedesk.key` (저장소 비밀 `TAURI_SIGNING_PRIVATE_KEY`) — 잃으면 이미 깐 앱이 새 판을 못 받는다.
키와 그 암호는 이 PC 밖(암호 관리기 등)에 한 부 더 둔다. 그래도 잃었으면 새 키를 만들어(`bun tauri signer generate`) `tauri.conf.json` 의 공개 키 · 저장소 비밀을 바꾸고,
이미 깐 PC 에는 새 설치 파일을 사람이 한 번 직접 깔게 알린다 — 그 뒤로는 다시 저절로 받는다.
공개 설치 파일명은 `ray-x64-setup.exe`로 고정한다. [레이 상세 페이지](https://decko.party/ray)의 버튼은 `https://github.com/deckoparty/ray/releases/latest/download/ray-x64-setup.exe`를 가리킨다. 출시 후 이 주소와 `latest.json`의 Windows 주소에서 같은 파일이 내려오는지 확인한다.

로컬에서 설치 파일까지: `TAURI_SIGNING_PRIVATE_KEY="$(cat ~/.tauri/filedesk.key)" bun tauri build --config src-tauri/tauri.release.json` (fd.exe 를 함께 넣는다).

## 앱 아이콘

원본은 `apps/desktop/src-tauri/icons/source.png` (1024px · 쪽빛 폴더에서 문서 여러 장이 부채꼴로 나온다: 맨 앞 흰 장이 최신판). 2026.11.13 Codex 이미지 생성으로 그렸다. 바꾸면 `bun tauri icon src-tauri/icons/source.png -o src-tauri/icons` (android · ios · Square* · StoreLogo · 64x64 · icns 는 지운다).

## 함정

| 증상 | 까닭 · 대응 |
| - | - |
| 오른쪽 메뉴의 「보내기」 · 「연결 프로그램」이 비어 열림 | 메뉴 동안 창 메시지를 IContextMenu2/3 으로 넘겨야 한다 (`fd-shell/src/menu.rs` 서브클래스) |
| 메뉴 · 끌기가 바로 닫힘 | 창을 가진 주 스레드에서 불러야 한다 (`lib.rs` `on_main`) |
| `windows` 크레이트에 `CMIC_MASK_UNICODE` 가 없다 | 0x4000 으로 직접 둔다 |
| 아이콘이 가끔 404 (pptx · txt) | 요청마다 스레드를 띄워 SHGetFileInfo 를 동시에 부르면 일부가 실패한다 — 아이콘 전담 STA 스레드 하나로 차례로 (`icon.rs` `worker`) |
| dll · log 아이콘만 실패 | 비트맵 직접 읽기가 안 되는 아이콘 꼴 — 검은 · 흰 바탕에 그려 투명도를 되살린다 (`draw_to_png`) |
| 시험 앱이 디버깅 포트를 안 연다 | 설치한 ray를 켜 둔 채면 같은 WebView2 데이터 폴더를 써서 그 브라우저에 붙는다 — 시험은 `WEBVIEW2_USER_DATA_FOLDER` 를 따로 준다 |
| 설치 파일에 넣은 fd.exe 가 깨짐 | `target/release/fd.exe` 를 바로 자원으로 쓰면 Tauri 가 같은 자리로 되복사한다 — `scripts/stage-cli.mjs` 가 `target/cli-stage` 로 옮겨 둔다 |
| 화면이 통째로 죽음 (`O is not a function`) | `useEffect(() => f(x))` 처럼 값을 돌려주면 React 가 그것을 정리 함수로 부른다 — 효과 본문은 늘 중괄호로 |
| 이름 바꾸던 글자가 사라짐 | 이름 칸이 열린 채 폴더를 다시 읽으면 선택을 다시 잡아 글자를 덮었다 — 열릴 때 한 번만 고른다 |
| 다른 줄을 눌러도 이름 칸 · 거르기 칸이 안 닫힘 | 줄 누르기가 preventDefault 라 초점이 남는다 — 이어지는 Delete · Enter 가 칸에 들어갔다. 줄을 누르면 입력 칸을 직접 닫는다 |
