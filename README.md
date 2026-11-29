# Rainmeter Rust

Windows x64에서 Rainmeter 스킨을 실행하는 독립 Rust 프로젝트입니다. 단일 스킨 INI 또는 기존 Rainmeter 프로필을 읽어 위젯을 표시합니다. BigSur와 Frieren의 스킨 12개로 검증했으며, 다른 스킨은 사용하는 미터·측정값·플러그인에 따라 호환성이 달라질 수 있습니다. [원본 Rainmeter 프로젝트](https://github.com/rainmeter/rainmeter)

## 실행하기

[Windows x64 릴리스](https://github.com/yr99032536-hue/rainmeter-rust/releases/latest)에서 ZIP을 받아 새 폴더에 풉니다. `rainmeter-rust.exe`와 함께 제공한 `Rainmeter.dll`을 같은 폴더에 두고, PowerShell에서 예제 위젯을 띄웁니다.

```powershell
.\rainmeter-rust.exe --skin .\bench\Parity.ini
```

기존 스킨 구성을 쓰려면 먼저 원본 Rainmeter를 종료합니다. WebNowPlaying은 로컬 포트 8974를 사용하므로 두 프로그램에서 동시에 구동하면 포트가 충돌할 수 있습니다. 아래 명령은 기본 경로에 설치한 Rainmeter의 스킨 프로필과 사용자가 이미 설치한 플러그인을 사용합니다.

```powershell
.\rainmeter-rust.exe --profile "$env:APPDATA\Rainmeter\Rainmeter.ini" --plugin-dir "$env:APPDATA\Rainmeter\Plugins" --plugin-dir "$env:ProgramFiles\Rainmeter\Plugins"
```

## 검증한 기능

- 중첩된 `@Include`, 변수, 날짜 치환, 문자열·이미지·막대·도형 미터를 읽습니다. Frieren 날짜 스킨은 번들 글꼴로 그렸고, 31일의 오전·오후에 해당하는 62가지 입력에서 최적화 전후의 글자와 배치가 일치했습니다.
- 클릭으로 앱과 링크를 엽니다. BigSur Gallery와 외부 설정 도우미에서 바꾼 값이 실행 중인 위젯에 반영되고 재시작 후에도 유지되는지 확인했습니다.
- 실제 x64 플러그인으로 EasyBlur의 배경 재생성, AudioLevel의 시험음 반응, WebNowPlaying의 곡 제목과 앨범 표지 교체를 확인했습니다. 같은 파일명에 새 표지를 저장했을 때도 화면이 갱신됩니다.

## 원본과 자원 사용량 비교

Windows x64 PC 한 대에서 **Rainmeter 4.5.28.3936**과 이 프로젝트의 최종 소스로 빌드한 설치본을 비교했습니다. 두 프로그램에 같은 12개 스킨과 같은 플러그인 DLL 세 개를 사용했습니다.

| 프로세스 지표 | 원본 Rainmeter | Rust | 원본 대비 감소 |
| --- | ---: | ---: | ---: |
| 전용 메모리 | 275.896 MiB | 42.016 MiB | 84.8% |
| 상주 메모리(Working Set) | 332.375 MiB | 77.266 MiB | 76.8% |
| CPU 사이클, 백만/초 | 168.925 | 11.577 | 93.1% |
| CPU 시간, ms/초 | 62.884 | 2.564 | 95.9% |

각 프로세스를 따로 시작하고 위젯과 플러그인이 준비된 뒤 8초를 기다려 12초 동안 측정했습니다. 실행 순서를 바꾸고, 측정 시작과 끝에 **같은 곡이 일시정지 상태이고 오디오 시각화가 무음인 구간**을 곡별로 같은 수만큼 선택했습니다. 표는 프로그램당 5회 중앙값입니다. CPU 시간의 관측 범위는 원본 6.455–113.376 ms/초, Rust 1.284–9.014 ms/초였습니다. GPU·데스크톱 합성기, 연속 재생 부하, 다른 PC에서의 성능은 이 수치의 범위 밖입니다. 배포 ZIP은 로컬 빌드 경로를 제거해 같은 소스에서 다시 빌드했습니다. [개별 측정값과 범위](bench/windows-x64.json)

## 소스에서 빌드하기

Windows x64의 Rust 툴체인과 링커가 필요합니다. MSVC 툴체인에서는 Visual Studio Build Tools의 C++ 빌드 도구를 설치합니다.

```powershell
cargo build --locked --workspace --release
cargo test --locked --workspace --release
.\target\release\rainmeter-rust.exe --skin .\bench\Parity.ini
```

## 라이선스

이 프로젝트의 소스는 GPL-2.0-only로 배포합니다. Rainmeter 스킨, 글꼴, 외부 플러그인에는 각 제작자의 라이선스가 적용됩니다. [라이선스 전문](LICENSE)
