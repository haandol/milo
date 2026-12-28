package deploystep

import (
	"context"
	"crypto/rand"
	"errors"
	"math/big"
	"strings"

	"github.com/aws/aws-lambda-go/cfn"
	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/cognitoidentityprovider"
	idptypes "github.com/aws/aws-sdk-go-v2/service/cognitoidentityprovider/types"
	"github.com/aws/aws-sdk-go-v2/service/ssm"
	ssmtypes "github.com/aws/aws-sdk-go-v2/service/ssm/types"
)

const errMissingSubject = failure("MissingSubject")

type operatorUsers interface {
	AdminGetUser(context.Context, *cognitoidentityprovider.AdminGetUserInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.AdminGetUserOutput, error)
	AdminCreateUser(context.Context, *cognitoidentityprovider.AdminCreateUserInput, ...func(*cognitoidentityprovider.Options)) (*cognitoidentityprovider.AdminCreateUserOutput, error)
}

type parameters interface {
	PutParameter(context.Context, *ssm.PutParameterInput, ...func(*ssm.Options)) (*ssm.PutParameterOutput, error)
}

// operatorStep is the installation's first operator, created once from an email address. The pool is retained, and so
// is its operator: removing the resource deletes no user.
func operatorStep(cfg aws.Config) Step {
	return Step{
		Title: "Operator bootstrap",
		ID:    func(_ cfn.Event, p Properties) string { return "operator-" + orNone(p["email"]) },
		Ensure: func(ctx context.Context, p Properties) (Data, error) {
			return ensureOperator(ctx, cognitoidentityprovider.NewFromConfig(cfg), ssm.NewFromConfig(cfg), p)
		},
	}
}

// ensureOperator answers the operator's subject. No invitation is sent; the temporary password goes to a SecureString
// parameter only this account can read, before the user exists. An existing user keeps its password and nothing is
// written for it.
func ensureOperator(ctx context.Context, users operatorUsers, store parameters, p Properties) (Data, error) {
	pool, email := p["userPoolId"], p["email"]
	existing, err := users.AdminGetUser(ctx, &cognitoidentityprovider.AdminGetUserInput{UserPoolId: &pool, Username: &email})
	if err == nil {
		return subject(existing.UserAttributes, "false")
	}
	if !missingUser(err) {
		return nil, err
	}
	password, err := newPassword(24)
	if err != nil {
		return nil, err
	}
	if _, err := store.PutParameter(ctx, &ssm.PutParameterInput{
		Name:        aws.String(p["parameterName"]),
		Value:       &password,
		Type:        ssmtypes.ParameterTypeSecureString,
		Overwrite:   aws.Bool(true),
		Description: aws.String("Temporary password of the first Milo operator; Cognito asks for a new one at first login."),
	}); err != nil {
		return nil, err
	}
	created, err := users.AdminCreateUser(ctx, &cognitoidentityprovider.AdminCreateUserInput{
		UserPoolId:        &pool,
		Username:          &email,
		TemporaryPassword: &password,
		MessageAction:     idptypes.MessageActionTypeSuppress,
		UserAttributes:    verifiedEmail(email),
	})
	if err != nil {
		return nil, err
	}
	if created.User == nil {
		return nil, errMissingSubject
	}
	return subject(created.User.Attributes, "true")
}

func orNone(value string) string {
	if value == "" {
		return "none"
	}
	return value
}

func missingUser(err error) bool {
	var missing *idptypes.UserNotFoundException
	return errors.As(err, &missing)
}

func verifiedEmail(address string) []idptypes.AttributeType {
	return []idptypes.AttributeType{
		{Name: aws.String("email"), Value: &address},
		{Name: aws.String("email_verified"), Value: aws.String("true")},
	}
}

func subjectOf(attributes []idptypes.AttributeType) string {
	for _, attribute := range attributes {
		if aws.ToString(attribute.Name) == "sub" {
			return aws.ToString(attribute.Value)
		}
	}
	return ""
}

func subject(attributes []idptypes.AttributeType, created string) (Data, error) {
	sub := subjectOf(attributes)
	if sub == "" {
		return nil, errMissingSubject
	}
	return Data{"Sub": sub, "Created": created}, nil
}

// passwordClasses are the characters of a password by the class the pool's password policy requires, without the ones
// people confuse.
var passwordClasses = []string{"ABCDEFGHJKLMNPQRSTUVWXYZ", "abcdefghijkmnopqrstuvwxyz", "23456789", "!#%+-=?@^_"}

// newPassword is a random password of the length with every class.
func newPassword(length int) (string, error) {
	all := strings.Join(passwordClasses, "")
	chars := make([]byte, 0, length)
	for len(chars) < length {
		set := all
		if len(chars) < len(passwordClasses) {
			set = passwordClasses[len(chars)]
		}
		index, err := random(len(set))
		if err != nil {
			return "", err
		}
		chars = append(chars, set[index])
	}
	for i := len(chars) - 1; i > 0; i-- {
		j, err := random(i + 1)
		if err != nil {
			return "", err
		}
		chars[i], chars[j] = chars[j], chars[i]
	}
	return string(chars), nil
}

func random(below int) (int, error) {
	n, err := rand.Int(rand.Reader, big.NewInt(int64(below)))
	if err != nil {
		return 0, err
	}
	return int(n.Int64()), nil
}
