package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"syscall"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"

	"savehub/server/internal/blobstore"
	"savehub/server/internal/server"
)

const usage = `用法：
  savehub-api                                  啟動服務
  savehub-api user create <名稱>               建立帳號，印出隨機密碼
  savehub-api user reset-password <名稱>       重設密碼並登出所有裝置
  savehub-api user quota <名稱>                查詢使用者儲存配額與已用量
  savehub-api user set-quota <名稱> <大小>     設定使用者儲存配額（如 10GiB、500MB）
  savehub-api user clear-quota <名稱>          解除使用者儲存配額（恢復無限制）
  savehub-api migrate                          只套用 migration
  savehub-api verify [--checksum]              比對資料庫與磁碟上的 blob
  savehub-api finish-restore                   還原備份後、重新開放前執行：換發世代並重新起算寬限期
  savehub-api catalog list|show|approve|reject|import|export
                                               遊戲規則清單本機審核與匯入匯出（詳見 docs/game-catalog-server.md）`

func main() {
	slog.SetDefault(slog.New(slog.NewJSONHandler(os.Stderr, nil)))
	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()
	if err := run(ctx, os.Args[1:]); err != nil {
		fmt.Fprintln(os.Stderr, "savehub-api:", err)
		os.Exit(1)
	}
}

func run(ctx context.Context, args []string) error {
	cfg, minFree, metricsAddr, err := loadConfig()
	if err != nil {
		return err
	}
	cmd := "serve"
	if len(args) > 0 {
		cmd, args = args[0], args[1:]
	}
	isUser := cmd == "user" && len(args) == 2 && (args[0] == "create" || args[0] == "reset-password")
	isQuota := isUserQuotaCommand(cmd, args)
	isCatalog := cmd == "catalog"
	flags := flag.NewFlagSet(cmd, flag.ContinueOnError)
	checksum := flags.Bool("checksum", false, "重算每個檔案的 SHA-256")
	if cmd == "verify" {
		if err := flags.Parse(args); err != nil {
			return err
		}
		args = flags.Args()
	}
	if !isUser && !isQuota && !isCatalog && (len(args) > 0 || (cmd != "serve" && cmd != "migrate" && cmd != "verify" && cmd != "finish-restore")) {
		return errors.New(usage)
	}
	if isQuota {
		if err := validateUserQuotaCommand(args); err != nil {
			return err
		}
	}

	// DATABASE_URL 留空時，pgx 會讀取 PGHOST、PGPASSWORD 等標準環境變數
	db, err := pgxpool.New(ctx, os.Getenv("DATABASE_URL"))
	if err != nil {
		return fmt.Errorf("資料庫設定錯誤: %w", err)
	}
	defer db.Close()
	if err := waitForDB(ctx, db); err != nil {
		return err
	}
	if err := server.Migrate(ctx, db); err != nil {
		return err
	}
	if cmd == "migrate" {
		return nil
	}

	blobs := blobstore.New(getenv("BLOB_DIR", "data/blobs"), minFree)
	srv := server.New(cfg, db, blobs)
	if isUser {
		do := srv.CreateUser
		if args[0] == "reset-password" {
			do = srv.ResetPassword
		}
		password, err := do(ctx, args[1])
		if err == nil {
			fmt.Printf("使用者：%s\n密碼：%s\n", args[1], password)
		}
		return err
	}
	if isQuota {
		return runUserQuotaCommand(ctx, srv, args, os.Stdout)
	}
	if isCatalog {
		return srv.RunCatalogAdmin(ctx, args, os.Stdin, os.Stdout)
	}
	if cmd == "finish-restore" {
		generation, err := srv.FinishRestore(ctx)
		if err == nil {
			fmt.Printf("已換發世代識別碼：%s\n寬限期已重新起算\n", generation)
		}
		return err
	}
	if err := server.AttachStorage(ctx, db, blobs); err != nil {
		return err
	}
	if cmd == "verify" {
		checked, bad, err := srv.Verify(ctx, *checksum)
		if err != nil {
			return err
		}
		fmt.Printf("已檢查 %d 個 blob，%d 個有問題\n", checked, bad)
		if bad > 0 {
			return errors.New("有 blob 遺失或損壞；僅當裝置已綁定路徑、符合篩選且持有相同內容時可由同步或手動補傳修復，否則請從備份還原")
		}
		return nil
	}
	return serve(ctx, srv, metricsAddr)
}

func serve(ctx context.Context, srv *server.Server, metricsAddr string) error {
	hs := &http.Server{
		Addr:              ":" + getenv("PORT", "8080"),
		Handler:           srv.Handler(),
		ReadHeaderTimeout: 10 * time.Second,
		IdleTimeout:       2 * time.Minute,
		// 讀寫期限由 handler 依進度延長；全域逾時會中斷大檔傳輸
	}
	go srv.RunCleanup(ctx)
	go srv.RunIntegrityPatrol(ctx)
	ms := startMetricsServer(metricsAddr, srv.MetricsHandler())
	eventsDone := make(chan struct{})
	go func() {
		defer close(eventsDone)
		srv.RunEvents(ctx)
	}()
	failed := make(chan error, 1)
	go func() { failed <- hs.ListenAndServe() }()
	slog.Info("listening", "addr", hs.Addr, "version", server.Version)
	select {
	case err := <-failed:
		return err
	case <-ctx.Done():
	}
	slog.Info("shutting down")
	shutdown, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	shutdownMetricsServer(shutdown, ms)
	err := hs.Shutdown(shutdown)
	select {
	case <-eventsDone: // Shutdown 不等待 WebSocket 連線
	case <-shutdown.Done():
	}
	return err
}

func waitForDB(ctx context.Context, db *pgxpool.Pool) error {
	var err error
	for range 30 {
		if err = db.Ping(ctx); err == nil {
			return nil
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-time.After(time.Second):
		}
	}
	return fmt.Errorf("無法連線資料庫: %w", err)
}

func loadConfig() (cfg server.Config, minFree int64, metricsAddr string, err error) {
	num := func(key string, fallback, min int64) int64 {
		v, perr := strconv.ParseInt(getenv(key, strconv.FormatInt(fallback, 10)), 10, 64)
		if perr != nil || v < min {
			err = errors.Join(err, fmt.Errorf("%s 必須是不小於 %d 的整數", key, min))
		}
		return v
	}
	cfg = server.Config{
		AllowRegistration: os.Getenv("ALLOW_REGISTRATION") == "true",
		MaxUploadBytes:    num("MAX_UPLOAD_BYTES", 64<<20, 1<<20),
		MaxBlobBytes:      num("MAX_BLOB_BYTES", 10<<30, 1<<20),
		GraceDays:         int(num("PURGE_GRACE_DAYS", 7, 1)),
		LoginPerMinute:    int(num("LOGIN_PER_MINUTE", 10, 1)),
	}
	minFree = num("MIN_FREE_BYTES", 1<<30, 0)
	var merr error
	metricsAddr, merr = loadMonitoringConfig(&cfg)
	err = errors.Join(err, merr)
	return cfg, minFree, metricsAddr, err
}

func getenv(key, fallback string) string {
	if value := os.Getenv(key); value != "" {
		return value
	}
	return fallback
}
