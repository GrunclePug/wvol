# wvol - a drop-down volume slider for Wayland bars.
# See LICENSE file for copyright and license details.

include config.mk

export CGO_ENABLED = 0

GEN = internal/proto/gen.go
SRC = $(shell find cmd internal -type f -name '*.go' 2>/dev/null) ${GEN} go.mod go.sum config.mk

all: build

build: bin/wvol

# A real file target, so `sudo make install` after `make` only copies and
# doesn't rebuild as root.
bin/wvol: ${SRC}
	@mkdir -p bin
	${GO} build ${GOFLAGS} -ldflags "${LDFLAGS}" -o $@ ./cmd/wvol

generate: ${GEN}

${GEN}: internal/proto/proto.go $(wildcard protocol/*.xml)
	${GO} generate ./internal/proto

# Opens the slider in the running Wayland session, as version dev.
run: ${GEN}
	${GO} run ./cmd/wvol

test: ${GEN}
	${GO} test -v ./...

fmt:
	${GO} fmt ./...

# staticcheck skips internal/proto: it is wlclgen output, not code
# maintained here.
lint: ${GEN}
	${GO} vet ./...
	${GO} tool staticcheck $$(${GO} list ./... | grep -v '/internal/proto$$')

clean:
	rm -rf bin ${GEN}

install: bin/wvol
	@mkdir -p ${DESTDIR}${PREFIX}/bin
	cp -f bin/wvol ${DESTDIR}${PREFIX}/bin
	@chmod 755 ${DESTDIR}${PREFIX}/bin/wvol

uninstall:
	rm -f ${DESTDIR}${PREFIX}/bin/wvol

.PHONY: all build generate run test fmt lint clean install uninstall
