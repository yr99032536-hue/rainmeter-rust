# Rainmeter Rust

Rainmeter는 Windows 바탕화면을 꾸미는 오픈소스 프로그램입니다. 화면 한쪽에 날짜와 시계를 띄우고, 자주 쓰는 앱이나 웹사이트를 아이콘 한 번으로 열 수 있습니다. 음악에 맞춰 움직이는 막대나 CPU·메모리 사용량도 표시할 수 있습니다. Windows에 로그인한 뒤에도 이런 위젯을 원하는 자리에 띄워 두고 씁니다.

**Rainmeter Rust**는 그 스킨을 Windows x64에서 실행하기 위해 Rust로 만든 독립 프로젝트입니다. 이미 꾸며 둔 바탕화면을 가능한 한 그대로 쓰면서, 계속 켜 두는 위젯의 메모리와 CPU 사용량을 줄이는 데 초점을 뒀습니다. 기존 Rainmeter의 스킨과 설정 파일을 읽어 배치를 불러옵니다.

[Windows x64 다운로드](https://github.com/yr99032536-hue/rainmeter-rust/releases/latest)

## 실제로 사용 중인 스킨 12개

![Rainmeter Rust에서 실행 중인 BigSur와 Frieren 스킨 12개. 날짜와 시계, 앱·웹 바로가기 7개, 독, 런처 버튼, 음악 플레이어, 오디오 시각화가 원래 배치에 표시된다.](docs/images/active-skins.png)

*평소 사용하던 BigSur와 Frieren 스킨을 실행 중에 캡처했습니다. 각 위젯의 위치를 유지하고, 바탕화면 배경과 작업 표시줄은 제외했습니다. 개인 바로가기와 음악 재생 정보는 가렸습니다. 오른쪽의 오디오 시각화는 짧은 테스트 음에 반응한 모습입니다.*

## Rainmeter에서 스킨은 어떻게 동작하나요?

Rainmeter에서 **스킨**은 위젯의 모양과 동작을 정한 설정입니다. 보통 `.ini` 파일이 중심이고, 필요한 아이콘·이미지·글꼴이 함께 들어 있습니다. 원본 Rainmeter에서는 작업 표시줄 알림 영역의 Rainmeter 아이콘에서 **관리(Manage)**를 열고 스킨을 불러옵니다. 바탕화면에 나타난 위젯을 원하는 곳으로 끌어 놓을 수 있습니다. [Rainmeter 관리 창 안내](https://docs.rainmeter.net/manual/user-interface/manage/)

시계 스킨을 예로 들면, **Measure**가 현재 시간을 읽고 **Meter**가 그 시간을 글자로 그립니다. 바로가기 스킨의 Meter는 아이콘을 그리고, 클릭 동작은 등록한 앱이나 웹 주소를 엽니다. 오디오 시각화 스킨은 AudioLevel 플러그인에서 소리 크기를 받아 막대를 그립니다. 여러 스킨이 같은 색이나 글꼴을 사용한다면, 공통 설정을 한 파일에 두고 `@Include`로 불러올 수 있습니다. [값을 읽는 Measure](https://docs.rainmeter.net/manual/measures/) · [화면을 그리는 Meter](https://docs.rainmeter.net/manual/meters/)

Rust 버전에서는 `--skin`으로 스킨 하나를 열거나 `--profile`에 기존 `Rainmeter.ini`를 지정해 사용하던 구성을 한 번에 불러옵니다. `Rainmeter.ini`에는 어떤 스킨이 켜져 있는지와 각 스킨의 위치가 들어 있습니다. 예를 들어 위 화면의 날짜, 바로가기, 음악 위젯은 각자 다른 스킨이지만, 프로필 하나로 함께 시작합니다. 지원 범위와 실행 명령은 아래에 정리했습니다.

## 원본보다 얼마나 적게 쓰나요?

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

ZIP에는 실행 파일, 플러그인 연결에 필요한 `Rainmeter.dll`, 예제 스킨이 들어 있습니다. BigSur와 Frieren 스킨, 스킨 전용 글꼴, 외부 플러그인은 각 제작자의 배포본을 사용합니다.

검증한 12개 스킨에서는 클릭으로 앱과 링크 열기, Frieren 날짜 표시, BigSur Gallery와 외부 설정 도우미의 변경 사항 저장 및 화면 반영을 확인했습니다. EasyBlur 배경 흐림, AudioLevel 오디오 표시, WebNowPlaying 곡 정보와 앨범 표지도 확인했습니다. 다른 스킨의 호환성은 스킨에서 쓰는 표시 요소, 데이터 항목, 플러그인에 따라 달라집니다.

### 음악 위젯에 곡 정보가 안 뜰 때

WebNowPlaying은 이 PC의 로컬 포트 8974를 사용합니다. Windows가 이 포트를 예약했거나 다른 프로그램이 사용 중이면, v0.1.1부터는 다른 위젯이 계속 시작되고 WebNowPlaying만 건너뜁니다. 곡 제목, 앨범 표지, 재생 제어는 포트가 비어 있는 상태에서 Rainmeter Rust를 다시 시작하면 사용할 수 있습니다.

## 소스에서 빌드하기

Windows x64용 Rust 툴체인과 링커가 필요합니다. MSVC 툴체인을 사용한다면 Visual Studio Build Tools의 C++ 빌드 도구를 설치합니다.

```powershell
cargo build --locked --workspace --release
cargo test --locked --workspace --release
.\target\release\rainmeter-rust.exe --skin .\bench\Parity.ini
```

## 라이선스

Rainmeter Rust의 소스는 GPL-2.0-only로 배포합니다. 스킨, 글꼴, 외부 플러그인에는 각 제작자의 라이선스가 적용됩니다. [라이선스 전문](LICENSE)
