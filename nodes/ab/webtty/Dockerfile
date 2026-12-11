# webtty's image: the static Linux executable of a webtty release of
# ashishbhatiya18/cli (source, tests and releases live there), checksum-
# verified, in a FROM scratch image. Built by .github/workflows/build-webtty.yml;
# to update webtty, bump VERSION to a newer webtty-v* release and push.
FROM alpine:3 AS fetch
ARG VERSION=0.1.0
ARG TARGETARCH=amd64
RUN apk add --no-cache ca-certificates curl
WORKDIR /fetch
RUN base="https://github.com/ashishbhatiya18/cli/releases/download/webtty-v${VERSION}" \
    && curl -fsSLO "$base/webtty_linux_${TARGETARCH}" -fsSLO "$base/checksums.txt" \
    && grep " webtty_linux_${TARGETARCH}\$" checksums.txt | sha256sum -c - \
    && install -m 755 "webtty_linux_${TARGETARCH}" /webtty \
    && printf 'app:x:1000:1000:app:/:/sbin/nologin\n' > /passwd \
    && printf 'app:x:1000:\n' > /group

FROM scratch
COPY --from=fetch /passwd /etc/passwd
COPY --from=fetch /group /etc/group
COPY --from=fetch /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=fetch /webtty /webtty
USER 1000:1000
ENV PORT=7681
EXPOSE 7681
ENTRYPOINT ["/webtty"]
