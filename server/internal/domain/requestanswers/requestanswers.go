// Package requestanswers holds how the answers recorded on a request become part of its text. The request
// statement a review cites (domain.RequestStatementPath) is in package domain.
package requestanswers

import (
	"strings"

	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/js"
	"github.com/haandol/milo/server/internal/jsjson"
)

// BodyWithAnswers is a request's source text with its recorded answers appended as ordinary request text, so
// later analysis receives them as fixed, untrusted input: sourceBody alone without answers, otherwise
// sourceBody, a blank line, "---" and a blank line, then each answer under its number from 1, the answering
// actor and its time as an ISO 8601 UTC text, then its questions and its body, one line each. answers are the
// request's stored answers as JSON objects (actorId, at, questions, body); a member that is not an object fails
// with internal_error.
func BodyWithAnswers(sourceBody string, answers []any) (string, error) {
	if len(answers) == 0 {
		return sourceBody, nil
	}
	lines := []string{sourceBody, "", "---", ""}
	for index, item := range answers {
		answer, ok := item.(*jsjson.Object)
		if !ok || answer == nil {
			return "", domain.NewError(domain.InternalError)
		}
		actorID, _ := answer.String("actorId")
		at, _ := answer.Number("at")
		body, _ := answer.String("body")
		section := []string{"### 추가 확인 답변 " + jsjson.FormatNumber(float64(index+1)) + " (" + actorID + ", " +
			js.ISOString(at) + ")", "질문:"}
		questions, _ := answer.Get("questions")
		list, _ := questions.([]any)
		for _, question := range list {
			text, _ := question.(string)
			section = append(section, "- "+text)
		}
		lines = append(lines, strings.Join(append(section, "답변:", body), "\n"))
	}
	return strings.Join(lines, "\n"), nil
}
