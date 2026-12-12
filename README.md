<h1 align="center">Rainmeter Rust</h1>
<p align="center"><strong>Windows x64 · Rust · Rainmeter 스킨 실행기</strong></p>

기존 Rainmeter 스킨과 배치를 불러와 Windows 바탕화면에 시계, 앱 바로가기, 음악 위젯을 띄웁니다. 오디오 막대처럼 자주 달라지는 부분만 다시 그려 화면 갱신에 쓰는 CPU 시간을 줄였습니다.

[Windows x64 다운로드](https://github.com/yr99032536-hue/rainmeter-rust/releases/latest) · [예제 위젯](#예제-위젯-띄우기) · [기존 스킨](#쓰던-rainmeter-스킨-불러오기) · [빌드](#소스에서-빌드하기)

## 실제로 사용 중인 스킨 12개

![Rainmeter Rust에서 실행 중인 BigSur와 Frieren 스킨 12개. 날짜와 시계, 앱·웹 바로가기 7개, 독, 런처 버튼, 음악 플레이어, 오디오 시각화가 원래 배치에 표시된다.](docs/images/active-skins.png)

*평소 사용하던 BigSur와 Frieren 스킨을 실행 중에 캡처했습니다. 각 위젯의 위치를 유지하고, 바탕화면 배경과 작업 표시줄은 제외했습니다. 개인 바로가기와 음악 재생 정보는 가렸습니다. 오른쪽의 오디오 시각화는 짧은 테스트 음에 반응한 모습입니다.*

## 어떤 부분을 최적화했나요?

스킨 12개와 플러그인 3개를 함께 실행한 한 대의 Windows PC에서 프로그램 전체의 초당 CPU 시간이 **23.40ms에서 5.20ms**로 줄었습니다. v0.1.3의 오디오 시각화 최적화 전후를 비교한 수치입니다. 원본 Rainmeter와 비교한 수치는 별도 표에 정리했습니다.

```mermaid
flowchart TD
  A["INI 스킨과 프로필"] --> B["Measure가 값 읽기"]
  B --> C["Meter가 표시 방법 결정"]
  C --> D{"겹치지 않는 단순 오디오 막대인가?"}
  D -->|예| E["색과 투명도 재사용 · 변경 구간 갱신"]
  D -->|아니요| F["일반 그리기 처리"]
  E --> G["Windows 위젯 창"]
  F --> G
```

## 예제 위젯 띄우기

1. 최신 릴리스에서 이름이 `windows-x64.zip`으로 끝나는 파일을 받아 새 폴더에 풉니다. [다운로드 페이지](https://github.com/yr99032536-hue/rainmeter-rust/releases/latest)
2. 압축을 푼 폴더에서 PowerShell을 엽니다. `rainmeter-rust.exe`와 `Rainmeter.dll`은 같은 폴더에 둡니다.
3. 아래 명령을 실행합니다. 바탕화면에 시계, 갱신 횟수, 막대가 나타납니다.

```powershell
.\rainmeter-rust.exe --skin .\bench\Parity.ini
```

![ZIP에 포함된 예제 위젯. 시계, 갱신 횟수, 녹색 막대가 표시된다.](docs/images/widget-preview.png)

## 쓰던 Rainmeter 스킨 불러오기

Rainmeter를 기본 위치에 설치했다면 아래 명령으로 현재 스킨 목록과 배치를 불러올 수 있습니다. 먼저 원본 Rainmeter를 종료한 뒤, 압축을 푼 폴더에서 실행합니다.

```powershell
.\rainmeter-rust.exe --profile "$env:APPDATA\Rainmeter\Rainmeter.ini" --plugin-dir "$env:APPDATA\Rainmeter\Plugins" --plugin-dir "$env:ProgramFiles\Rainmeter\Plugins"
```

ZIP에는 `rainmeter-rust.exe`, 플러그인 연결용 `Rainmeter.dll`, 스킨 명령 전달용 `Rainmeter.exe`, 패키지 설치용 `SkinInstaller.exe`와 예제 스킨이 들어 있습니다. BigSur와 Frieren 스킨, 스킨 전용 글꼴, 외부 플러그인은 각 제작자의 배포본을 사용합니다.

검증한 12개 스킨에서는 클릭으로 앱과 링크 열기, Frieren 날짜 표시, BigSur Gallery와 외부 설정 도우미의 변경 사항 저장 및 화면 반영을 확인했습니다. EasyBlur 배경 흐림, AudioLevel 오디오 표시, WebNowPlaying 곡 정보와 앨범 표지도 확인했습니다. 다른 스킨의 호환성은 스킨에서 쓰는 표시 요소, 데이터 항목, 플러그인에 따라 달라집니다.

### 새 스킨 하나가 뜨지 않을 때

프로필을 열면 Rust가 활성 스킨을 하나씩 불러옵니다. 내장 Lua 5.1 인터프리터는 달력·타이머·일출 시각 같은 스킨의 스크립트를 실행합니다. Lua 초기화가 실패하거나 필요한 DLL을 찾지 못하면 해당 창을 건너뛰고 다른 위젯을 표시합니다. Gallery에서 다른 변형을 여는 도중 실패하면 기존 창을 유지합니다. 일반 실행에서는 실패한 파일과 이유를 `%LOCALAPPDATA%\Rainmeter Rust\logs\skin-errors.log`에 남깁니다.

프로필 인수에 `--check`를 덧붙이면 창을 띄우지 않고 설정을 검사합니다. 한 항목이라도 읽지 못하면 종료 코드는 1입니다. 플러그인 DLL을 불러오고 첫 화면을 그리는 단계는 실제 실행에서 확인할 수 있습니다. 설치 폴더 전체의 스킨 변형을 검사하려면 다음 명령을 사용하세요.

```powershell
python bench/check-installed-skins.py .\target\release\rainmeter-rust.exe "$env:USERPROFILE\Documents\Rainmeter\Skins" .\skin-check.csv
```

### 음악 위젯에 곡 정보가 안 뜰 때

WebNowPlaying 브라우저 연결은 로컬 포트 8974를 사용합니다. 이 포트를 열 수 없거나 DLL이 없으면 Rainmeter Rust가 Windows에 등록된 미디어 세션에서 제목, 제작자, 썸네일, 재생 상태와 시간을 읽습니다. 브라우저가 Windows에 세션을 제공하는 영상이나 음악에서 이 방식이 작동합니다. 이 경로에서 브라우저별 볼륨과 원본 커버 URL은 제공되지 않습니다.

## Rainmeter에서 스킨은 어떻게 동작하나요?

Rainmeter에서 **스킨**은 위젯의 모양과 동작을 정한 설정입니다. 보통 `.ini` 파일이 중심이고, 필요한 아이콘·이미지·글꼴이 함께 들어 있습니다. 원본 Rainmeter에서는 작업 표시줄 알림 영역의 Rainmeter 아이콘에서 **관리(Manage)**를 열고 스킨을 불러옵니다. 바탕화면에 나타난 위젯을 원하는 곳으로 끌어 놓을 수 있습니다. [Rainmeter 관리 창 안내](https://docs.rainmeter.net/manual/user-interface/manage/)

시계 스킨을 예로 들면, **Measure**가 현재 시간을 읽고 **Meter**가 그 시간을 글자로 그립니다. 바로가기 스킨의 Meter는 아이콘을 그리고, 클릭 동작은 등록한 앱이나 웹 주소를 엽니다. 오디오 시각화 스킨은 AudioLevel 플러그인에서 소리 크기를 받아 막대를 그립니다. 여러 스킨이 같은 색이나 글꼴을 사용한다면, 공통 설정을 한 파일에 두고 `@Include`로 불러올 수 있습니다. [값을 읽는 Measure](https://docs.rainmeter.net/manual/measures/) · [화면을 그리는 Meter](https://docs.rainmeter.net/manual/meters/)

Rust 버전에서는 `--skin`으로 스킨 하나를 열거나 `--profile`에 기존 `Rainmeter.ini`를 지정해 사용하던 구성을 한 번에 불러옵니다. `Rainmeter.ini`에는 어떤 스킨이 켜져 있는지와 각 스킨의 위치가 들어 있습니다. 예를 들어 위 화면의 날짜, 바로가기, 음악 위젯은 각자 다른 스킨이지만, 프로필 하나로 함께 시작합니다. 지원 범위와 실행 명령은 아래에 정리했습니다.

## 오디오 시각화가 움직일 때 얼마나 줄었나요?

같은 오디오를 재생하며 v0.1.3에서 그리기와 화면 전달에 쓰인 CPU 사이클이 **91.4%** 줄었습니다. 같은 스킨 12개와 플러그인 3개를 함께 띄웠을 때 프로그램 전체의 CPU 사이클은 **84.6%** 줄었습니다.

| 측정 항목 | 최적화 전 | v0.1.3 |
| --- | ---: | ---: |
| 시각화의 AudioLevel 호출, 백만 사이클/초 | 8.51 | 9.41 |
| 시각화의 그리기와 화면 전달, 백만 사이클/초 | 185.15 | 16.00 |
| 프로그램 전체, 백만 사이클/초 | 154.45 | 23.84 |
| 프로그램 전체 CPU 시간, ms/초 | 23.40 | 5.20 |
| 프로그램 전용 메모리 | 40.73 MiB | 40.82 MiB |
| 프로그램 RAM 점유량 | 75.81 MiB | 74.72 MiB |

단계별 CPU는 시각화 스킨 하나를 띄워 각 3회, 전체 자원은 스킨 12개를 띄워 각 5회 번갈아 측정한 중앙값입니다. 각 회차는 약 6초입니다. 동일한 측정값으로 재생한 10개 시각화 프레임의 픽셀이 일치했습니다. [회차별 측정 데이터](bench/visualizer-windows-x64.json)

## 이전 릴리스와 원본 Rainmeter 비교

한 대의 Windows PC에서 같은 12개 스킨과 같은 플러그인 3개로 비교했습니다. Rainmeter Rust v0.1.0의 **전용 메모리는 275.9 MiB에서 42.0 MiB로**, **초당 CPU 시간은 62.9 ms에서 2.6 ms로** 줄었습니다.

![원본 Rainmeter의 사용량을 100%로 놓았을 때 Rust의 사용량. 전용 메모리 15.2%, 상주 메모리 23.2%, CPU 사이클 6.9%, CPU 시간 4.1%.](docs/images/resource-usage.png)

| 프로세스에서 측정한 항목 | Rainmeter 4.5.28.3936 | Rainmeter Rust v0.1.0 | 원본 대비 감소 |
| --- | ---: | ---: | ---: |
| 전용 메모리 | 275.896 MiB | 42.016 MiB | **84.8%** |
| 상주 메모리 | 332.375 MiB | 77.266 MiB | **76.8%** |
| 초당 CPU 사이클 | 168.925백만 | 11.577백만 | **93.1%** |
| 초당 CPU 시간 | 62.884 ms | 2.564 ms | **95.9%** |

전용 메모리는 프로그램만 사용하는 메모리입니다. 상주 메모리는 공유 영역을 포함해 측정 시점에 실제 RAM에 올라와 있는 메모리입니다. 초당 CPU 시간은 1초 동안 프로그램에 배정된 CPU 실행 시간을 뜻합니다.

표는 프로그램별 5회 측정의 중앙값입니다. BigSur와 Frieren 스킨 12개에 EasyBlur, WebNowPlaying, AudioLevel을 연결했습니다. 위젯이 준비된 뒤 8초를 기다리고 12초 동안 측정했습니다. 시작과 끝에 같은 곡이 일시정지돼 있고 오디오 시각화가 무음인 구간을 맞췄습니다. CPU 시간은 회차에 따라 원본 6.455~113.376 ms, Rust 1.284~9.014 ms로 편차가 있었습니다. 이 결과는 해당 PC의 프로세스 자원 사용량이며, GPU 사용량이나 음악을 계속 재생하는 상황은 별도로 측정해야 합니다. [회차별 측정 데이터](bench/windows-x64.json)

v0.1.2에 포함된 Windows 미디어 연동을 켠 상태에서 같은 12개 스킨으로 12초 동안 한 번 더 측정했습니다. Rust의 상주 메모리는 **64.4 MiB**, 전용 메모리는 **34.8 MiB**, 초당 CPU 시간은 **5.204 ms**였습니다. 위 표의 원본 기록보다 상주 메모리는 80.6%, 전용 메모리는 87.4%, 초당 CPU 시간은 91.7% 적었습니다. 원본은 WebNowPlaying DLL을 사용했고 이 v0.1.2 재측정은 Windows 미디어 연동을 사용했습니다. 구성이 다른 두 시점의 관측값입니다.

## 소스에서 빌드하기

Windows x64용 Rust 툴체인과 Lua를 빌드할 C 컴파일러가 필요합니다. MSVC에서는 Visual Studio Build Tools의 C++ 빌드 도구를, GNU에서는 MinGW 호환 컴파일러와 dlltool을 사용합니다. 배포 실행 파일에는 인터프리터가 포함됩니다.

```powershell
cargo build --locked --workspace --release
cargo test --locked --workspace --release
.\target\release\rainmeter-rust.exe --skin .\bench\Parity.ini
```

## 변경 기록

<details>
<summary>v0.1.3과 v0.1.2의 변경 사항 및 호환성 검사 범위</summary>

### v0.1.3에서 달라진 점

- 오디오 시각화처럼 겹치지 않는 단순 막대는 색과 투명도 계산 결과를 재사용하고 길이가 바뀐 부분만 다시 그립니다. 스킨 제작자가 설정을 바꿀 필요 없이 Rust 엔진에서 적용됩니다.
- 새 스킨이나 레이아웃을 열 때는 플러그인과 첫 화면을 확인한 뒤 교체합니다. 준비 중 오류가 나면 기존 창과 설정을 유지합니다. 실행 중 오류로 닫힌 스킨은 메모리와 그래픽 객체를 바로 해제합니다.
- 트레이의 관리 창에서 스킨을 전환하고 레이아웃을 저장할 수 있습니다. `SkinInstaller.exe`는 `.rmskin`을 설치하고, `Rainmeter.exe`는 스킨 도우미의 명령을 실행 중인 Rust 엔진에 전달합니다.
- Line·Bitmap, 다중 Shape, 내장 Measure, Lua와 구형 플러그인 지원을 넓혔습니다. Windows x64 한 대에서 스킨 428개의 설정을 검사했고, 그중 실사용 스킨 12개는 실제 창과 주요 동작을 확인했습니다.

### v0.1.2에서 달라진 점

- Lua 5.1, 레지스트리와 드라이브 정보, 원형 게이지와 히스토그램을 지원합니다. 날짜 형식과 언어, 측정값에 연동된 크기·글꼴·투명도, 버튼으로 바꾼 설정의 갱신도 개선했습니다.
- WebNowPlaying이 로컬 포트를 열 수 없으면 Windows 미디어 세션을 사용합니다. YouTube 영상의 제목, 제작자, 썸네일, 재생 상태와 시간 표시를 실제로 확인했습니다.
- 한 Windows PC에서 설치된 스킨 428개를 설정 검사에 통과시켰습니다. 이전에 실패하던 53개는 실제 창과 주요 동작을 확인했습니다. 그중 9개는 해당 BigSur 설치본에 누락된 공용 리소스를 복구한 상태에서 검증했습니다.

</details>

## 라이선스

Rainmeter Rust의 소스는 GPL-2.0-only로 배포합니다. 스킨, 글꼴, 외부 플러그인에는 각 제작자의 라이선스가 적용됩니다. [라이선스 전문](LICENSE)
