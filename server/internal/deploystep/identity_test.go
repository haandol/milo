package deploystep

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	idp "github.com/aws/aws-sdk-go-v2/service/cognitoidentityprovider"
	idptypes "github.com/aws/aws-sdk-go-v2/service/cognitoidentityprovider/types"
	"github.com/aws/aws-sdk-go-v2/service/secretsmanager"
	"github.com/aws/aws-sdk-go-v2/service/ssm"
	ssmtypes "github.com/aws/aws-sdk-go-v2/service/ssm/types"
)

// pool is a Cognito user pool that requires MFA, with one user at most, and the stores beside it. Every write is
// recorded in order; fail names the call that fails.
type pool struct {
	exists     bool
	registered bool
	password   string
	secretCode string
	challenge  idptypes.ChallengeNameType
	now        time.Time
	fail       string
	calls      []string
	created    *idp.AdminCreateUserInput
	parameter  *ssm.PutParameterInput
	secret     *secretsmanager.PutSecretValueInput
}

const totpSecret = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ"

func newPool() *pool {
	return &pool{secretCode: totpSecret, challenge: idptypes.ChallengeNameTypeMfaSetup, now: time.Unix(1_234_567_890, 0)}
}

func (p *pool) call(name string) error {
	p.calls = append(p.calls, name)
	if p.fail == name {
		return errors.New("the call failed")
	}
	return nil
}

var sub = []idptypes.AttributeType{{Name: aws.String("sub"), Value: aws.String("subject")}}

func (p *pool) AdminGetUser(context.Context, *idp.AdminGetUserInput, ...func(*idp.Options)) (*idp.AdminGetUserOutput, error) {
	if p.fail == "get" {
		return nil, errors.New("the call failed")
	}
	if !p.exists {
		return nil, &idptypes.UserNotFoundException{}
	}
	out := &idp.AdminGetUserOutput{UserAttributes: sub}
	if p.registered {
		out.UserMFASettingList = []string{"SOFTWARE_TOKEN_MFA"}
	}
	return out, nil
}

func (p *pool) AdminCreateUser(_ context.Context, in *idp.AdminCreateUserInput, _ ...func(*idp.Options)) (*idp.AdminCreateUserOutput, error) {
	p.created, p.exists = in, true
	return &idp.AdminCreateUserOutput{User: &idptypes.UserType{Attributes: sub}}, p.call("create")
}

func (p *pool) AdminDeleteUser(context.Context, *idp.AdminDeleteUserInput, ...func(*idp.Options)) (*idp.AdminDeleteUserOutput, error) {
	if !p.exists {
		return nil, &idptypes.UserNotFoundException{}
	}
	p.exists = false
	return nil, p.call("delete")
}

func (p *pool) AdminDeleteSoftwareToken(context.Context, *idp.AdminDeleteSoftwareTokenInput, ...func(*idp.Options)) (*idp.AdminDeleteSoftwareTokenOutput, error) {
	p.registered = false
	return nil, p.call("forget totp")
}

func (p *pool) AdminSetUserPassword(_ context.Context, in *idp.AdminSetUserPasswordInput, _ ...func(*idp.Options)) (*idp.AdminSetUserPasswordOutput, error) {
	if !in.Permanent {
		return nil, errors.New("the agent cannot answer a new-password challenge")
	}
	p.password = *in.Password
	return nil, p.call("password")
}

func (p *pool) AdminInitiateAuth(_ context.Context, in *idp.AdminInitiateAuthInput, _ ...func(*idp.Options)) (*idp.AdminInitiateAuthOutput, error) {
	if p.registered || in.AuthParameters["PASSWORD"] != p.password || in.AuthFlow != idptypes.AuthFlowTypeAdminUserPasswordAuth || *in.ClientId != "client" {
		return nil, &idptypes.NotAuthorizedException{}
	}
	return &idp.AdminInitiateAuthOutput{ChallengeName: p.challenge, Session: aws.String("signed-in")}, p.call("sign in")
}

func (p *pool) AssociateSoftwareToken(_ context.Context, in *idp.AssociateSoftwareTokenInput, _ ...func(*idp.Options)) (*idp.AssociateSoftwareTokenOutput, error) {
	if *in.Session != "signed-in" {
		return nil, &idptypes.NotAuthorizedException{}
	}
	return &idp.AssociateSoftwareTokenOutput{SecretCode: &p.secretCode, Session: aws.String("associated")}, p.call("associate")
}

func (p *pool) VerifySoftwareToken(_ context.Context, in *idp.VerifySoftwareTokenInput, _ ...func(*idp.Options)) (*idp.VerifySoftwareTokenOutput, error) {
	// The code of the RFC 6238 test secret at the RFC's time 1234567890, cut to six digits.
	if *in.Session != "associated" || *in.UserCode != "005924" {
		return &idp.VerifySoftwareTokenOutput{Status: idptypes.VerifySoftwareTokenResponseTypeError}, p.call("verify")
	}
	p.registered = true
	return &idp.VerifySoftwareTokenOutput{Status: idptypes.VerifySoftwareTokenResponseTypeSuccess}, p.call("verify")
}

func (p *pool) AdminSetUserMFAPreference(_ context.Context, in *idp.AdminSetUserMFAPreferenceInput, _ ...func(*idp.Options)) (*idp.AdminSetUserMFAPreferenceOutput, error) {
	if !in.SoftwareTokenMfaSettings.Enabled || !in.SoftwareTokenMfaSettings.PreferredMfa {
		return nil, errors.New("the TOTP is not what a sign-in asks for")
	}
	return nil, p.call("prefer totp")
}

func (p *pool) PutParameter(_ context.Context, in *ssm.PutParameterInput, _ ...func(*ssm.Options)) (*ssm.PutParameterOutput, error) {
	p.parameter = in
	return nil, p.call("parameter")
}

func (p *pool) PutSecretValue(_ context.Context, in *secretsmanager.PutSecretValueInput, _ ...func(*secretsmanager.Options)) (*secretsmanager.PutSecretValueOutput, error) {
	p.secret = in
	return nil, p.call("secret")
}

var operatorProperties = Properties{"userPoolId": "pool", "email": "operator@example.com", "parameterName": "/milo/operator/initial-password"}

func TestTheFirstOperatorIsCreatedOnceWithoutAnInvitation(t *testing.T) {
	t.Parallel()
	p := newPool()
	data, err := ensureOperator(t.Context(), p, p, operatorProperties)
	if err != nil || data["Sub"] != "subject" || data["Created"] != "true" || len(data) != 2 {
		t.Fatalf("data %v, error %v", data, err)
	}
	// The password is kept before the user exists, so no user is left whose password nobody can read.
	if !slices.Equal(p.calls, []string{"parameter", "create"}) {
		t.Errorf("writes %v", p.calls)
	}
	if p.parameter.Type != ssmtypes.ParameterTypeSecureString || *p.parameter.Name != "/milo/operator/initial-password" ||
		*p.parameter.Value != *p.created.TemporaryPassword || len(*p.parameter.Value) != 24 {
		t.Error("the temporary password is not in the encrypted parameter")
	}
	if p.created.MessageAction != idptypes.MessageActionTypeSuppress || *p.created.Username != "operator@example.com" {
		t.Errorf("the user was created as %+v", p.created)
	}
}

func TestAnExistingOperatorIsLeftAsItIs(t *testing.T) {
	t.Parallel()
	p := newPool()
	p.exists = true
	data, err := ensureOperator(t.Context(), p, p, operatorProperties)
	if err != nil || data["Sub"] != "subject" || data["Created"] != "false" || len(p.calls) != 0 {
		t.Errorf("data %v, error %v, writes %v", data, err, p.calls)
	}
}

func TestNoOperatorIsCreatedWhenItsPasswordCannotBeKept(t *testing.T) {
	t.Parallel()
	for _, fail := range []string{"get", "parameter"} {
		p := newPool()
		p.fail = fail
		if _, err := ensureOperator(t.Context(), p, p, operatorProperties); err == nil || p.created != nil {
			t.Errorf("%s: error %v, created %v", fail, err, p.created != nil)
		}
	}
}

var agentProperties = Properties{"userPoolId": "pool", "clientId": "client", "username": "installation-agent@milo.invalid", "secretArn": "secret"}

func ensurePoolAgent(t *testing.T, p *pool) (Data, error) {
	return ensureAgent(t.Context(), p, p, func() time.Time { return p.now }, agentProperties)
}

func TestTheAgentGetsAPasswordAndATOTPOnlyItsSecretHolds(t *testing.T) {
	t.Parallel()
	setup := []string{"password", "sign in", "associate", "verify", "prefer totp", "secret"}
	for name, test := range map[string]struct {
		exists bool
		first  string
	}{"a new agent": {false, "create"}, "an agent again": {true, "forget totp"}} {
		p := newPool()
		p.exists, p.registered = test.exists, test.exists
		data, err := ensurePoolAgent(t, p)
		if err != nil || len(data) != 1 || data["Sub"] != "subject" {
			t.Fatalf("%s: data %v, error %v", name, data, err)
		}
		if !slices.Equal(p.calls, append([]string{test.first}, setup...)) {
			t.Errorf("%s: calls %v", name, p.calls)
		}
		var secret map[string]string
		if err := json.Unmarshal([]byte(*p.secret.SecretString), &secret); err != nil {
			t.Fatal(err)
		}
		if *p.secret.SecretId != "secret" || len(secret) != 2 || secret["password"] != p.password || len(p.password) != 40 || secret["totp"] != totpSecret {
			t.Errorf("%s: the secret does not hold the password and the TOTP secret", name)
		}
		if !test.exists && (p.created.MessageAction != idptypes.MessageActionTypeSuppress || p.created.TemporaryPassword != nil) {
			t.Errorf("%s: the user was created with an invitation or a temporary password", name)
		}
	}
}

func TestTheSecretIsWrittenOnlyOnceTheAgentCanSignInWithIt(t *testing.T) {
	t.Parallel()
	for about, test := range map[string]struct {
		change func(*pool)
		want   string
	}{
		"another challenge":    {func(p *pool) { p.challenge = idptypes.ChallengeNameTypeSmsMfa }, "UnexpectedChallenge"},
		"no TOTP secret":       {func(p *pool) { p.secretCode = "" }, "NoTotpSecret"},
		"an unreadable secret": {func(p *pool) { p.secretCode = "not base32!" }, "InvalidTotpSecret"},
		"a refused code":       {func(p *pool) { p.now = p.now.Add(time.Hour) }, "TotpNotVerified"},
		"a failed call":        {func(p *pool) { p.fail = "prefer totp" }, "Error"},
	} {
		p := newPool()
		test.change(p)
		if _, err := ensurePoolAgent(t, p); err == nil || name(err) != test.want || p.secret != nil {
			t.Errorf("%s: error %v, secret written %v", about, err, p.secret != nil)
		}
	}
}

func TestRemovingTheAgentDeletesItsUser(t *testing.T) {
	t.Parallel()
	p := newPool()
	p.exists = true
	for range 2 {
		if err := removeAgent(t.Context(), p, agentProperties); err != nil || p.exists {
			t.Errorf("error %v, user left %v", err, p.exists)
		}
	}
	p.exists, p.fail = true, "delete"
	if err := removeAgent(t.Context(), p, agentProperties); err == nil {
		t.Error("a failed deletion was reported as done")
	}
}

func TestATOTPIsTheOneCognitoExpects(t *testing.T) {
	t.Parallel()
	// The SHA-1 vectors of RFC 6238, cut to six digits.
	for at, want := range map[int64]string{59: "287082", 1111111109: "081804", 1234567890: "005924", 2000000000: "279037", 20000000000: "353130"} {
		if got, err := totp(totpSecret, time.Unix(at, 0)); err != nil || got != want {
			t.Errorf("at %d: %s, %v", at, got, err)
		}
	}
	if got, err := totp(strings.ToLower(totpSecret)+"==", time.Unix(59, 0)); err != nil || got != "287082" {
		t.Errorf("lower case with padding: %s, %v", got, err)
	}
}
