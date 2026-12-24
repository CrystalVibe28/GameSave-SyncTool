FROM golang:1.27-alpine AS build

WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY cmd ./cmd
RUN go build -o /out/savehub-api ./cmd/savehub-api

FROM alpine:3.25

COPY --from=build /out/savehub-api /usr/local/bin/savehub-api
EXPOSE 8080
CMD ["savehub-api"]
