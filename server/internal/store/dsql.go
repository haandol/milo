package store

import (
	"context"
	"errors"
	"fmt"
	"os"
	"regexp"
	"strings"
	"time"

	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/feature/dsql/auth"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

const (
	dsqlAdmin       = "admin"
	dsqlIdleTimeout = 600 * time.Second
	dsqlMaxLifetime = 3300 * time.Second
)

var dsqlHost = regexp.MustCompile(`\.dsql[^.]*\.([^.]+)\.on\.aws$`)

// dsqlConfig connects to an Aurora DSQL endpoint (or cluster identifier) as the Node connector does: database
// postgres on port 5432 over verified TLS, with a fresh IAM authentication token for each connection — the
// admin token for the admin user.
func dsqlConfig(ctx context.Context, options Options) (*pgxpool.Config, error) {
	host, region := options.Endpoint, options.Region
	cluster := !strings.Contains(host, ".")
	if region == "" && !cluster {
		if match := dsqlHost.FindStringSubmatch(host); match != nil {
			region = match[1]
		}
	}
	for _, name := range []string{"AWS_REGION", "AWS_DEFAULT_REGION"} {
		if region == "" {
			region = os.Getenv(name)
		}
	}
	if region == "" {
		return nil, errors.New("store: the DSQL region is not specified and cannot be read from the endpoint")
	}
	if cluster {
		host = host + ".dsql." + region + ".on.aws"
	}
	user := options.User
	if user == "" {
		user = dsqlAdmin
	}
	credentials := options.Credentials
	if credentials == nil {
		loaded, err := config.LoadDefaultConfig(ctx, config.WithRegion(region))
		if err != nil {
			return nil, err
		}
		credentials = loaded.Credentials
	}
	poolConfig, err := pgxpool.ParseConfig(fmt.Sprintf("host=%s port=5432 dbname=postgres sslmode=verify-full", host))
	if err != nil {
		return nil, err
	}
	poolConfig.ConnConfig.User = user
	poolConfig.MaxConnIdleTime = dsqlIdleTimeout
	poolConfig.MaxConnLifetime = dsqlMaxLifetime
	poolConfig.BeforeConnect = func(ctx context.Context, connection *pgx.ConnConfig) error {
		generate := auth.GenerateDbConnectAuthToken
		if user == dsqlAdmin {
			generate = auth.GenerateDBConnectAdminAuthToken
		}
		token, err := generate(ctx, host, region, credentials)
		if err != nil {
			return errors.New("store: cannot sign a DSQL authentication token")
		}
		connection.Password = token
		return nil
	}
	return poolConfig, nil
}
