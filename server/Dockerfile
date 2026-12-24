FROM golang:1.27-alpine AS build

WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY cmd ./cmd
COPY internal ./internal
RUN CGO_ENABLED=0 go build -trimpath -o /out/savehub-api ./cmd/savehub-api

FROM alpine:3.25

COPY --from=build /out/savehub-api /usr/local/bin/savehub-api
# 具名 volume 首次建立時會沿用此目錄的擁有者
RUN mkdir -p /data/blobs && chown 1000:1000 /data/blobs
USER 1000:1000
EXPOSE 8080
HEALTHCHECK --start-period=30s CMD wget -qO /dev/null http://127.0.0.1:8080/api/v1/health || exit 1
CMD ["savehub-api"]
