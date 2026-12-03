# Disk Sweeper

macOS, Windows, Linux에서 디스크를 어디서 많이 쓰는지 찾아주는 데스크톱 앱입니다.
Rust와 [GPUI](https://gpui-ce.github.io/)(Zed의 UI 프레임워크, 커뮤니티 에디션)로 만들었고, vim 키로 폴더를 오갑니다.

## 기능

- 시작 화면에 홈 폴더와 마운트된 드라이브/볼륨, 각 볼륨의 사용량과 여유 공간 표시 (Windows는 네트워크 드라이브 문자도 `(network)`로 표시)
- 폴더를 열면 하위 항목을 **실제 디스크 점유 크기(할당 크기)** 순으로 정렬
  - macOS/Linux: `st_blocks × 512` (`du`와 같은 값)
  - Windows: `GetCompressedFileSizeW`를 클러스터 크기로 올림 (압축, 희소 파일, OneDrive 클라우드 전용 파일 반영)
- 백그라운드 병렬 스캔(rayon). 스캔 중에도 UI가 멈추지 않고 크기가 실시간으로 늘어남
- 한 번 스캔한 폴더는 하위 폴더까지 메모리에 캐시되어 다시 들어가면 즉시 표시
- 하드링크는 한 번만 계산, 심볼릭 링크/정션은 따라가지 않음
- 가상 파일시스템(`/proc`, `/sys`, `/dev`, `/run`, macOS `/System/Volumes/Data`, `/Volumes`)은 상위 스캔에서 건너뛰고 "skipped"로 표시. 직접 열면 그때 스캔

## 키

| 키 | 동작 |
| --- | --- |
| `j` / `k` (↓ / ↑) | 아래 / 위로 이동. `5j`처럼 숫자 접두어 사용 가능 |
| `l` / `Enter` (→) | 폴더 열기 (마우스 더블클릭도 가능) |
| `h` / `Backspace` (←) | 상위 폴더로. 드라이브 최상위에서는 위치 목록으로 |
| `gg` / `G` | 맨 위 / 맨 아래 (`5G`: 5번째 항목) |
| `Ctrl-d` / `Ctrl-u` | 반 페이지 아래 / 위 |
| `Ctrl-f` / `Ctrl-b` (PgDn / PgUp) | 한 페이지 아래 / 위 |
| `H` / `M` / `L` | 화면 맨 위 / 가운데 / 맨 아래 항목 |
| `r` | 현재 폴더 다시 스캔 |
| `s` | 정렬 기준 전환 (크기 ↔ 이름) |
| `~` | 홈 폴더로 |
| `?` | 키 도움말 |
| `Space` / `v` | 항목 마크 / 해제 (여러 개 선택) |
| `dd` | 선택 항목(마크가 있으면 마크한 항목들)을 휴지통으로 |
| `D` | 휴지통을 거치지 않고 영구 삭제 (두 번 확인) |
| `Esc` | 마크 해제, 도움말 닫기 |
| `q` | 종료 |

## 빌드

Rust 1.95 이상이 필요합니다.

```sh
cargo run --release
```

### 터미널 창 없이 실행하기

- **macOS**: `scripts/bundle-macos.sh`를 실행하면 `target/release/bundle/Disk Sweeper.app`이 만들어집니다. Finder에서 더블클릭하면 터미널 없이 열립니다. `scripts/bundle-macos.sh --install`은 `~/Applications`에 복사까지 합니다.
- **Windows**: `cargo build --release` 후 `target\release\disk-sweeper.exe`를 더블클릭하면 콘솔 창 없이 앱 창만 뜹니다.

Linux에서는 먼저 다음 패키지를 설치하세요 (Ubuntu 기준).

```sh
sudo apt-get install libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libvulkan-dev libx11-xcb-dev libxcb1-dev libfontconfig-dev libssl-dev libzstd-dev
```

## 구조

| 파일 | 역할 |
| --- | --- |
| `src/main.rs` | 앱 시작, 창 열기 |
| `scripts/bundle-macos.sh` | macOS `.app` 번들 만들기 |
| `assets/icon.*` | 앱 아이콘 (`icon.svg` 원본, macOS `.icns`, Windows `.ico`) |
| `build.rs` | Windows exe에 아이콘 넣기 |
| `src/app.rs` | GPUI 화면, 키 바인딩, 목록 렌더링 |
| `src/scan.rs` | 백그라운드 스캔(`ScanJob`)과 스캔 캐시(`ScanCache`) |
| `src/size.rs` | OS별 할당 크기 계산, 크기 표기 |
| `src/roots.rs` | 홈 폴더와 드라이브/볼륨 목록 |
| `src/ops.rs` | 삭제(휴지통/영구), 보호 경로 검사, 삭제 로그 |

스캔·캐시·크기 계산·삭제는 GPUI와 무관한 순수 Rust 코드라 `cargo test`로 검증합니다.

## 삭제

파일과 폴더(안의 내용 전체 포함) 모두 지울 수 있습니다.

- `dd`는 OS 휴지통(macOS 휴지통, Windows 휴지통, Linux freedesktop Trash)으로 옮겨서 되돌릴 수 있습니다.
- `D`는 휴지통을 거치지 않고 바로 지웁니다. 확인을 두 번 받습니다.
- `Space`/`v`로 여러 항목을 마크하면 마크한 항목 전체가 대상이 됩니다. 상태바에 마크 개수와 합계가 나옵니다.
- 확인 대화상자에 대상 경로, 크기, 항목 수, 합계를 보여주고 `y`/`Enter`로 진행, `n`/`Esc`로 취소합니다.
- 삭제가 끝나면 다시 스캔하지 않고 현재 목록과 모든 상위 폴더 합계를 바로 줄입니다.
- 심볼릭 링크를 지우면 링크만 지우고 링크가 가리키는 대상은 건드리지 않습니다.
- 보호 경로는 지울 수 없습니다: 드라이브 최상위, 볼륨 마운트 지점, 홈 폴더와 그 상위 폴더, OS 시스템 폴더(`/System`, `/usr/bin`, `/etc`, `C:\Windows`, `Program Files` 등과 그 안).
- 스캔 중인 폴더에서는 스캔이 끝난 뒤에 지울 수 있습니다.
- 모든 삭제 시도는 로그에 남습니다: macOS `~/Library/Logs/disk-sweeper/delete.log`, Windows `%LOCALAPPDATA%\disk-sweeper\delete.log`, Linux `~/.local/state/disk-sweeper/delete.log`.

파일을 바꾸는 코드는 모두 `src/ops.rs` 한 곳에 있습니다.
