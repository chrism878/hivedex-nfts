# Only packs the finished program, so nothing is compiled on the server.
FROM alpine:3.22
RUN adduser -D -u 1000 nft && mkdir /data && chown nft /data
COPY --chmod=755 hivedex-nftd /usr/local/bin/hivedex-nftd
USER nft
ENV DATA_DIR=/data BIND=0.0.0.0:8095
VOLUME /data
CMD ["hivedex-nftd"]
