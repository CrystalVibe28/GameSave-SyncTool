package main

import (
	"context"
	"errors"
	"fmt"
	"io"
	"math"
	"strconv"
	"strings"

	"savehub/server/internal/server"
)

func isUserQuotaCommand(cmd string, args []string) bool {
	if cmd != "user" || len(args) == 0 {
		return false
	}
	switch args[0] {
	case "quota", "clear-quota":
		return len(args) == 2
	case "set-quota":
		return len(args) == 3
	default:
		return false
	}
}

func validateUserQuotaCommand(args []string) error {
	if len(args) >= 2 && strings.TrimSpace(args[1]) == "" {
		return errors.New("使用者名稱不可為空")
	}
	if len(args) == 3 && args[0] == "set-quota" {
		if _, err := parseQuotaBytes(args[2]); err != nil {
			return err
		}
	}
	return nil
}

func runUserQuotaCommand(ctx context.Context, srv *server.Server, args []string, out io.Writer) error {
	var (
		q   server.UserQuota
		err error
	)
	switch args[0] {
	case "quota":
		q, err = srv.GetUserQuota(ctx, args[1])
	case "set-quota":
		limit, perr := parseQuotaBytes(args[2])
		if perr != nil {
			return perr
		}
		q, err = srv.SetUserQuota(ctx, args[1], limit)
	case "clear-quota":
		q, err = srv.ClearUserQuota(ctx, args[1])
	default:
		return errors.New(usage)
	}
	if err != nil {
		return err
	}
	_, err = io.WriteString(out, formatUserQuota(q))
	return err
}

func formatUserQuota(q server.UserQuota) string {
	limit := "無限制"
	if q.QuotaBytes != nil {
		limit = fmt.Sprintf("%d bytes", *q.QuotaBytes)
	}
	return fmt.Sprintf("使用者：%s\n儲存配額：%s\n已計入配額用量：%d bytes\n", q.Username, limit, q.QuotaUsedBytes)
}

// parseQuotaBytes 解析非負配額大小字串。
// 支援純整數位元組，以及 B、K/KiB、M/MiB、G/GiB、T/TiB（1024 進位）與 KB、MB、GB、TB（1000 進位），不分大小寫。
func parseQuotaBytes(raw string) (int64, error) {
	s := strings.TrimSpace(raw)
	if s == "" {
		return 0, errors.New("配額不可為空（範例：1073741824、512MiB、10GiB、5GB；若要解除限制請使用 user clear-quota）")
	}
	i := 0
	for i < len(s) && s[i] >= '0' && s[i] <= '9' {
		i++
	}
	if i == 0 {
		return 0, fmt.Errorf("配額格式錯誤 %q（範例：1073741824、512MiB、10GiB、5GB；若要解除限制請使用 user clear-quota）", raw)
	}
	num, err := strconv.ParseInt(s[:i], 10, 64)
	if err != nil || num < 0 {
		return 0, fmt.Errorf("配額數值超出範圍 %q", raw)
	}
	unit := strings.ToUpper(strings.TrimSpace(s[i:]))
	var mult int64
	switch unit {
	case "", "B":
		mult = 1
	case "K", "KIB":
		mult = 1 << 10
	case "M", "MIB":
		mult = 1 << 20
	case "G", "GIB":
		mult = 1 << 30
	case "T", "TIB":
		mult = 1 << 40
	case "KB":
		mult = 1_000
	case "MB":
		mult = 1_000_000
	case "GB":
		mult = 1_000_000_000
	case "TB":
		mult = 1_000_000_000_000
	default:
		return 0, fmt.Errorf("不支援的配額單位 %q（支援 B、K/KiB、M/MiB、G/GiB、T/TiB、KB、MB、GB、TB）", raw)
	}
	if num > math.MaxInt64/mult {
		return 0, fmt.Errorf("配額超出 int64 上限 %q", raw)
	}
	return num * mult, nil
}
