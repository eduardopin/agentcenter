#!/usr/bin/env bash
# Capturas da GUI em modo fixture: cada snapshot sintetico em 3 larguras e 2
# temas, sem ler a maquina (AGENTCENTER_SNAPSHOT_JSON).
#
#   scripts/capture-gui.sh [--detail|--reclaim] [fixture ...]   # padrao: tipico-40 nomes-longos vazio uma
#   OUT=target/screenshots BIN=target/release/agentcenter
#   SIZES="1280x800 840x700 360x640" THEMES="light dark"
#
# Saida: $OUT/<fixture>-<LxA>-<tema>.png (4 x 3 x 2 = 24). O tema e forcado
# por ADW_DEBUG_COLOR_SCHEME=prefer-light|prefer-dark. Falha (exit 1) se uma
# captura nao sair, se o PNG nao tiver o tamanho pedido, se o GTK reclamar
# do CSS ou se a app acusar `agentcenter: overflow:` (rolagem lateral com
# hadjustment.upper > page_size, widget fora da janela, rotulo cortado; ver
# measure.rs). Cada linha ok traz band_px, a altura da faixa da maquina
# (e reclaim_pids com --reclaim).
#
# --detail: abre na partida o detalhe da sessao com mais processos
# (AGENTCENTER_DETAIL=busiest, C11): lado a lado com a lista em 1280 e 840,
# empurrado por cima dela em 360. Saida: $OUT/<fixture>-detail-<LxA>-<tema>.png.
# DETAIL_SESSION=<pid> abre outra sessao (padrao busiest). DETAIL_BACK=1
# volta do detalhe logo depois (navigation.pop, a acao de Esc), com o foco
# visivel: a captura mostra a lista e falha se o foco nao voltar a uma linha.
# Janela inativa (tela apagada, sem foco do compositor): a app forca a janela
# ativa e o :focus-visible da linha e a linha ok diz forced=active,focus_visible.
# Fixture sem sessao (vazio) nao tem detalhe e fica de fora do padrao.
#
# --reclaim: abre na pagina Reclaim (AGENTCENTER_PAGE=reclaim, C12). A janela
# do reclaim pede 10 ticks com taxas, entao a captura espera 12 frames de
# dados (measure.rs); com o tick de 200 ms sai em ~2,5 s. Padrao: tipico-40
# (ociosas por status e por CPU), nomes-longos e vazio (estado sem ociosas).
# Saida: $OUT/<fixture>-reclaim-<LxA>-<tema>.png. Nao combina com --detail.
# Precisa de sessao grafica (WAYLAND_DISPLAY, DISPLAY ou BROADWAY_DISPLAY).
#
# SCALES="1.0" (padrao): escala de texto de cada captura (AGENTCENTER_TEXT_SCALE,
# 1.0 = 96 dpi), aplicada so ao processo, sem tocar no GSettings. Com mais de
# uma escala, ou uma diferente de 1.0, o nome ganha `-s<escala>`:
# $OUT/<fixture>-<LxA>-<tema>-s<escala>.png.
# THEMES aceita light, dark, high-contrast (= high-contrast-light) e
# high-contrast-dark: alto contraste liga ADW_DEBUG_HIGH_CONTRAST=1 sobre o
# esquema claro ou escuro.
#
# --matrix: as 4 fixtures x SIZES="360x640 1280x800" x SCALES="1.0 1.5 2.0" x
# THEMES="light dark high-contrast" (72 capturas), uma linha de estado por
# combinacao (overflow, size, css) e exit 0 so com 0 falhas e 0 linhas
# `agentcenter: overflow:`. SIZES, SCALES e THEMES do ambiente valem sobre os
# padroes da matriz; combina com --detail.
# detail_verdict <detail_settled> <detail_capped> <detail_x>: the app's three
# lines for a --detail capture. Prints the failure and returns 1 when a line is
# missing, the app gave up waiting for the push (detail_capped=1), or the page
# is not at rest (detail_x is 0 at rest, 67 mid push). Defined before anything
# runs so a test can source this file (measure.rs).
detail_verdict() {
    local settled=$1 capped=$2 x=$3
    if [[ -z $settled || $capped != 0 ]] ||
        ! awk -v x="$x" 'BEGIN { exit !(x != "" && x >= -1.5 && x <= 1.5) }'; then
        echo "agentcenter: overflow: the detail transition never settled (detail_settled=${settled:-none} detail_capped=${capped:-none} detail_x=${x:-none})"
        return 1
    fi
}
[[ ${BASH_SOURCE[0]} != "$0" ]] && return 0

set -euo pipefail
cd "$(dirname "$0")/.."

OUT=${OUT:-target/screenshots}
BIN=${BIN:-target/release/agentcenter}
MATRIX=
for arg in "$@"; do
    [[ $arg == --matrix ]] && MATRIX=1
done
if [[ -n $MATRIX ]]; then
    SIZES=${SIZES:-"360x640 1280x800"}
    SCALES=${SCALES:-"1.0 1.5 2.0"}
    THEMES=${THEMES:-"light dark high-contrast"}
else
    SIZES=${SIZES:-"1280x800 840x700 360x640"}
    SCALES=${SCALES:-"1.0"}
    THEMES=${THEMES:-"light dark"}
fi
FIXTURES_DIR=crates/agentcenter/tests/fixtures/snapshots
DETAIL=
PAGE=
args=()
for arg in "$@"; do
    case $arg in
        --detail) DETAIL=${DETAIL_SESSION:-busiest} ;;
        --reclaim) PAGE=reclaim ;;
        --matrix) ;;
        -*) echo "capture-gui: unknown option $arg (only --detail, --reclaim, --matrix)" >&2; exit 2 ;;
        *) args+=("$arg") ;;
    esac
done
if [[ -n $DETAIL && -n $PAGE ]]; then
    echo "capture-gui: --detail and --reclaim open different pages; pick one" >&2
    exit 2
fi
if ((${#args[@]})); then
    fixtures=("${args[@]}")
elif [[ -n $PAGE ]]; then
    fixtures=(tipico-40 nomes-longos vazio)
elif [[ -n $DETAIL ]]; then
    fixtures=(tipico-40 nomes-longos uma)
else
    fixtures=(tipico-40 nomes-longos vazio uma)
fi

if [[ -z ${WAYLAND_DISPLAY:-} && -z ${DISPLAY:-} && -z ${BROADWAY_DISPLAY:-} ]]; then
    echo "capture-gui: no WAYLAND_DISPLAY, DISPLAY or BROADWAY_DISPLAY: needs a graphical session" >&2
    exit 2
fi
if [[ ! -x $BIN ]]; then
    cargo build --release -p agentcenter >&2
fi
mkdir -p "$OUT"

# theme_env <theme>: prints the ADW_DEBUG_* assignments that force it.
theme_env() {
    case $1 in
        light | dark) echo "ADW_DEBUG_COLOR_SCHEME=prefer-$1" ;;
        high-contrast | high-contrast-light) echo "ADW_DEBUG_COLOR_SCHEME=prefer-light ADW_DEBUG_HIGH_CONTRAST=1" ;;
        high-contrast-dark) echo "ADW_DEBUG_COLOR_SCHEME=prefer-dark ADW_DEBUG_HIGH_CONTRAST=1" ;;
        *) return 1 ;;
    esac
}

png_size() { python3 -I -c 'import struct, sys; b = open(sys.argv[1], "rb").read(24); print("%dx%d" % struct.unpack(">II", b[16:24]))' "$1"; }

# A volta (DETAIL_BACK) espera a transicao, que com a tela apagada passa de
# 0,75 s: 600 ms por tick poem a captura (3 frames) depois dela. INTERVAL_MS
# troca o tick.
interval=${INTERVAL_MS:-200}
[[ ${DETAIL_BACK:-} == 1 ]] && interval=${INTERVAL_MS:-600}
read -ra scale_list <<<"$SCALES"
n=0 failed=0 overflows=0
for fx in "${fixtures[@]}"; do
    json=$FIXTURES_DIR/$fx.json
    [[ -f $json ]] || { echo "capture-gui: no fixture $json" >&2; exit 2; }
    for size in $SIZES; do
        for theme in $THEMES; do
            for scale in "${scale_list[@]}"; do
                theme_vars=$(theme_env "$theme") || { echo "capture-gui: unknown theme $theme" >&2; exit 2; }
                suffix=
                if ((${#scale_list[@]} > 1)) || [[ $scale != 1.0 ]]; then suffix=-s$scale; fi
                png=$OUT/$fx${DETAIL:+-detail}${PAGE:+-$PAGE}-$size-$theme$suffix.png
                settled='' detail_x=''
                # A popover that the live session's pointer or keyboard opened
                # on the capture window (the gauges are menu buttons) is not a
                # layout defect: when it is the only overflow, capture again.
                for _ in 1 2 3; do
                    rm -f "$png"
                    # 200 ms por tick: os 3 frames de dados da captura saem em ~0,5 s.
                    # shellcheck disable=SC2086
                    err=$(env -u ADW_DEBUG_HIGH_CONTRAST $theme_vars AGENTCENTER_TEXT_SCALE=$scale \
                        AGENTCENTER_SNAPSHOT_JSON=$json AGENTCENTER_SNAPSHOT_INTERVAL_MS=$interval \
                        AGENTCENTER_NON_UNIQUE=1 \
                        AGENTCENTER_DETAIL=$DETAIL AGENTCENTER_DETAIL_BACK=${DETAIL_BACK:-} \
                        AGENTCENTER_PAGE=$PAGE \
                        AGENTCENTER_SCREENSHOT=$png AGENTCENTER_SCREENSHOT_SIZE=$size \
                        timeout 30 "$BIN" 2>&1 >"$OUT/.stdout") || true
                    grep -q 'agentcenter: overflow:' <<<"$err" || break
                    grep 'agentcenter: overflow:' <<<"$err" | grep -qv GtkPopover && break
                done
                got=$([[ -s $png ]] && png_size "$png" || echo none)
                band=$(sed -n 's/^band_px=//p' "$OUT/.stdout")
                back=$(sed -n 's/^back_focus=//p' "$OUT/.stdout")
                forced=$(sed -n 's/^back_forced=//p' "$OUT/.stdout")
                pids=$(sed -n 's/^reclaim_pids=\([^ ]*\).*/\1/p' "$OUT/.stdout")
                # Sem reclaim_pids= a janela nao encheu: a captura seria o "watching".
                if [[ -n $PAGE ]] && ! grep -q '^reclaim_pids=' "$OUT/.stdout"; then
                    err+="${err:+; }agentcenter: overflow: the reclaim window never filled (no reclaim_pids=)"
                fi
                # detail_px=0: o detalhe nao foi desenhado (a captura so tem a faixa).
                if [[ -n $DETAIL && ${DETAIL_BACK:-} != 1 ]]; then
                    detail_px=$(sed -n 's/^detail_px=//p' "$OUT/.stdout")
                    # The app holds the capture until the push animation ends and caps
                    # the wait itself (detail_capped=1, measure.rs); no sleep here.
                    settled=$(sed -n 's/^detail_settled=//p' "$OUT/.stdout")
                    capped=$(sed -n 's/^detail_capped=//p' "$OUT/.stdout")
                    detail_x=$(sed -n 's/^detail_x=//p' "$OUT/.stdout")
                    if ! verdict=$(detail_verdict "$settled" "$capped" "$detail_x"); then
                        err+="${err:+; }$verdict"
                    fi
                    if [[ ${detail_px:-0} -le 0 ]]; then
                        err+="${err:+; }agentcenter: overflow: the detail never showed (detail_px=${detail_px:-none})"
                    fi
                fi
                if [[ -n $DETAIL && ${DETAIL_BACK:-} == 1 && $back != GtkListItemWidget\ in=GtkListView* ]]; then
                    err+="${err:+; }agentcenter: overflow: back from the detail left the focus on ${back:-nothing}"
                fi
                found=$(grep -c 'agentcenter: overflow:' <<<"$err" || true)
                overflows=$((overflows + found))
                if [[ $got != "$size" ]] || grep -qiE 'css|theme parser|agentcenter: (overflow|AGENTCENTER_DETAIL|AGENTCENTER_TEXT_SCALE)' <<<"$err"; then
                    echo "FAIL $png: size $got${err:+, stderr: $err}" >&2
                    failed=$((failed + 1))
                else
                    echo "ok   $png overflow=none clipping=none band_px=${band:-?}${settled:+ detail_settled=$settled detail_x=$detail_x}${PAGE:+ reclaim_pids=${pids:-none}}${back:+ back_focus=$back}${forced:+ forced=$forced}"
                    n=$((n + 1))
                fi
            done
        done
    done
done
rm -f "$OUT/.stdout"
echo "capture-gui: $n PNG in $OUT, $failed failed, $overflows overflow lines"
((failed == 0 && overflows == 0))
