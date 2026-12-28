package deploystep

import (
	"context"
	"crypto/hmac"
	"crypto/sha1"
	"encoding/base32"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"time"

	"github.com/aws/aws-lambda-go/cfn"
	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/cognitoidentityprovider"
	idptypes "github.com/aws/aws-sdk-go-v2/service/cognitoidentityprovider/types"
	"github.com/aws/aws-sdk-go-v2/service/secretsmanager"
)

type agentUsers interface {
	operatorUsers
	AdminDeleteUser(context.Context, *cognitoidentityprovider.AdminDeleteUserInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.AdminDeleteUserOutput, error)
	AdminDeleteSoftwareToken(context.Context, *cognitoidentityprovider.AdminDeleteSoftwareTokenInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.AdminDeleteSoftwareTokenOutput, error)
	AdminSetUserPassword(context.Context, *cognitoidentityprovider.AdminSetUserPasswordInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.AdminSetUserPasswordOutput, error)
	AdminInitiateAuth(context.Context, *cognitoidentityprovider.AdminInitiateAuthInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.AdminInitiateAuthOutput, error)
	AssociateSoftwareToken(context.Context, *cognitoidentityprovider.AssociateSoftwareTokenInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.AssociateSoftwareTokenOutput, error)
	VerifySoftwareToken(context.Context, *cognitoidentityprovider.VerifySoftwareTokenInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.VerifySoftwareTokenOutput, error)
	AdminSetUserMFAPreference(context.Context, *cognitoidentityprovider.AdminSetUserMFAPreferenceInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.AdminSetUserMFAPreferenceOutput, error)
}

type secretWriter interface {
	PutSecretValue(context.Context, *secretsmanager.PutSecretValueInput, ...func(*secretsmanager.Options)) (*secretsmanager.PutSecretValueOutput, error)
}

// agentStep is the installation agent, a non-human user of the installation's Cognito pool. Disabling the agent
// removes its user.
func agentStep(cfg aws.Config) Step {
	return Step{
		Title: "Installation agent step",
		ID:    func(_ cfn.Event, p Properties) string { return "installation-agent-" + orNone(p["username"]) },
		Ensure: func(ctx context.Context, p Properties) (Data, error) {
			return ensureAgent(ctx, cognitoidentityprovider.NewFromConfig(cfg), secretsmanager.NewFromConfig(cfg), time.Now, p)
		},
		Remove: func(ctx context.Context, p Properties) error {
			return removeAgent(ctx, cognitoidentityprovider.NewFromConfig(cfg), p)
		},
	}
}

// ensureAgent creates the user if it is missing, without an invitation, then gives it a new password and a new TOTP,
// which the pool's required MFA asks for: an earlier TOTP is removed, the new password is set, one sign-in through the
// agent's client receives the MFA setup challenge, and its session associates and verifies the TOTP Cognito generates.
// Only then are both written to the agent's secret, together, and nowhere else: not to the answer, the log or any
// other resource. A failure in between leaves the step failed and the agent unable to sign in; the deployment rolls
// back, which runs this again and replaces both.
func ensureAgent(ctx context.Context, users agentUsers, secrets secretWriter, now func() time.Time, p Properties) (Data, error) {
	pool, username := p["userPoolId"], p["username"]
	sub := ""
	existing, err := users.AdminGetUser(ctx, &cognitoidentityprovider.AdminGetUserInput{UserPoolId: &pool, Username: &username})
	switch {
	case err == nil:
		sub = subjectOf(existing.UserAttributes)
		if slices.Contains(existing.UserMFASettingList, "SOFTWARE_TOKEN_MFA") {
			if _, err := users.AdminDeleteSoftwareToken(ctx, &cognitoidentityprovider.AdminDeleteSoftwareTokenInput{
				UserPoolId: &pool, Username: &username,
			}); err != nil {
				return nil, err
			}
		}
	case missingUser(err):
		created, err := users.AdminCreateUser(ctx, &cognitoidentityprovider.AdminCreateUserInput{
			UserPoolId:     &pool,
			Username:       &username,
			MessageAction:  idptypes.MessageActionTypeSuppress,
			UserAttributes: verifiedEmail(username),
		})
		if err != nil {
			return nil, err
		}
		if created.User != nil {
			sub = subjectOf(created.User.Attributes)
		}
	default:
		return nil, err
	}
	password, err := newPassword(40)
	if err != nil {
		return nil, err
	}
	if _, err := users.AdminSetUserPassword(ctx, &cognitoidentityprovider.AdminSetUserPasswordInput{
		UserPoolId: &pool, Username: &username, Password: &password, Permanent: true,
	}); err != nil {
		return nil, err
	}
	started, err := users.AdminInitiateAuth(ctx, &cognitoidentityprovider.AdminInitiateAuthInput{
		UserPoolId:     &pool,
		ClientId:       aws.String(p["clientId"]),
		AuthFlow:       idptypes.AuthFlowTypeAdminUserPasswordAuth,
		AuthParameters: map[string]string{"USERNAME": username, "PASSWORD": password},
	})
	if err != nil {
		return nil, err
	}
	if started.ChallengeName != idptypes.ChallengeNameTypeMfaSetup || aws.ToString(started.Session) == "" {
		return nil, failure("UnexpectedChallenge")
	}
	associated, err := users.AssociateSoftwareToken(ctx, &cognitoidentityprovider.AssociateSoftwareTokenInput{Session: started.Session})
	if err != nil {
		return nil, err
	}
	secret := aws.ToString(associated.SecretCode)
	if secret == "" || aws.ToString(associated.Session) == "" {
		return nil, failure("NoTotpSecret")
	}
	code, err := totp(secret, now())
	if err != nil {
		return nil, err
	}
	verified, err := users.VerifySoftwareToken(ctx, &cognitoidentityprovider.VerifySoftwareTokenInput{
		Session:            associated.Session,
		UserCode:           &code,
		FriendlyDeviceName: aws.String("milo-installation-agent"),
	})
	if err != nil {
		return nil, err
	}
	if verified.Status != idptypes.VerifySoftwareTokenResponseTypeSuccess {
		return nil, failure("TotpNotVerified")
	}
	if _, err := users.AdminSetUserMFAPreference(ctx, &cognitoidentityprovider.AdminSetUserMFAPreferenceInput{
		UserPoolId:               &pool,
		Username:                 &username,
		SoftwareTokenMfaSettings: &idptypes.SoftwareTokenMfaSettingsType{Enabled: true, PreferredMfa: true},
	}); err != nil {
		return nil, err
	}
	value, err := json.Marshal(struct {
		Password string `json:"password"`
		TOTP     string `json:"totp"`
	}{password, secret})
	if err != nil {
		return nil, err
	}
	if _, err := secrets.PutSecretValue(ctx, &secretsmanager.PutSecretValueInput{
		SecretId: aws.String(p["secretArn"]), SecretString: aws.String(string(value)),
	}); err != nil {
		return nil, err
	}
	if sub == "" {
		return nil, errMissingSubject
	}
	return Data{"Sub": sub}, nil
}

// removeAgent deletes the agent's user; one already gone is no failure.
func removeAgent(ctx context.Context, users agentUsers, p Properties) error {
	_, err := users.AdminDeleteUser(ctx, &cognitoidentityprovider.AdminDeleteUserInput{
		UserPoolId: aws.String(p["userPoolId"]), Username: aws.String(p["username"]),
	})
	if missingUser(err) {
		return nil
	}
	return err
}

// totp is the RFC 6238 code of a base32 secret at a time, with HMAC-SHA1, 30-second steps and 6 digits: what Cognito
// verifies.
func totp(secret string, at time.Time) (string, error) {
	key, err := base32.StdEncoding.WithPadding(base32.NoPadding).DecodeString(strings.ToUpper(strings.TrimRight(secret, "=")))
	if err != nil {
		return "", failure("InvalidTotpSecret")
	}
	var counter [8]byte
	binary.BigEndian.PutUint64(counter[:], uint64(at.Unix()/30))
	mac := hmac.New(sha1.New, key)
	mac.Write(counter[:])
	digest := mac.Sum(nil)
	offset := digest[len(digest)-1] & 0xf
	return fmt.Sprintf("%06d", binary.BigEndian.Uint32(digest[offset:])&0x7fffffff%1_000_000), nil
}
