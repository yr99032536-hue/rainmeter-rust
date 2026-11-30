# Rainmeter Rust

Rainmeter는 Windows 바탕화면에 시계, 달력, 앱 바로가기, 음악 재생 정보 같은 위젯을 올려두는 프로그램입니다. Rainmeter에서는 위젯의 모양과 동작을 정한 파일 묶음을 **스킨**이라고 부릅니다. [Rainmeter 공식 사이트](https://www.rainmeter.net/)

**Rainmeter Rust**는 이런 스킨을 Windows x64에서 실행하는 독립 Rust 프로젝트입니다. 이미 꾸민 바탕화면을 최대한 그대로 쓰면서, 늘 켜 두는 위젯에 드는 메모리와 CPU 사용량을 줄이기 위해 만들었습니다. 기존 Rainmeter 설정을 그대로 불러오거나, ZIP에 들어 있는 예제 위젯으로 먼저 써볼 수 있습니다.

[Windows x64 다운로드](https://github.com/yr99032536-hue/rainmeter-rust/releases/latest)

![Rainmeter Rust에서 예제 스킨을 실행한 화면. 짙은 배경 위에 시계와 갱신 횟수, 녹색 막대가 표시된다.](docs/images/widget-preview.png)

*배포본으로 실행한 예제 스킨입니다. 시계와 갱신 횟수가 매초 바뀝니다.*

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
3. 아래 명령을 실행합니다. 바탕화면에 위 그림과 같은 시계, 갱신 횟수, 막대가 나타납니다.

```powershell
.\rainmeter-rust.exe --skin .\bench\Parity.ini
```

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
