package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"reflect"
	"slices"
	"strings"
)

// sameJSON reports where two JSON texts hold different values. Object keys may be in any order; absent, null
// and an empty list or object are all different.
func sameJSON(original, encoded []byte) error {
	var want, got any
	if err := json.Unmarshal(original, &want); err != nil {
		return err
	}
	if err := json.Unmarshal(encoded, &got); err != nil {
		return err
	}
	return difference("", want, got)
}

func difference(path string, want, got any) error {
	switch want := want.(type) {
	case map[string]any:
		object, ok := got.(map[string]any)
		if !ok {
			return fmt.Errorf("%s: %s became %s", place(path), shape(want), shape(got))
		}
		for key, value := range want {
			other, present := object[key]
			if !present {
				return fmt.Errorf("%s: dropped", place(path+"/"+key))
			}
			if err := difference(path+"/"+key, value, other); err != nil {
				return err
			}
		}
		for key := range object {
			if _, present := want[key]; !present {
				return fmt.Errorf("%s: added as %s", place(path+"/"+key), shape(object[key]))
			}
		}
		return nil
	case []any:
		list, ok := got.([]any)
		if !ok || len(list) != len(want) {
			return fmt.Errorf("%s: %s became %s", place(path), shape(want), shape(got))
		}
		for i := range want {
			if err := difference(fmt.Sprintf("%s/%d", path, i), want[i], list[i]); err != nil {
				return err
			}
		}
		return nil
	default:
		if !reflect.DeepEqual(want, got) {
			return fmt.Errorf("%s: %s became %s", place(path), shape(want), shape(got))
		}
		return nil
	}
}

func place(path string) string {
	if path == "" {
		return "(root)"
	}
	return path
}

// shape names a value's kind without its content, which may be a person's text.
func shape(value any) string {
	switch value := value.(type) {
	case nil:
		return "null"
	case map[string]any:
		return fmt.Sprintf("an object of %d keys", len(value))
	case []any:
		return fmt.Sprintf("a list of %d items", len(value))
	default:
		return fmt.Sprintf("a %T", value)
	}
}

// node is a JSON value with each object's keys in the order the text states them.
type node struct {
	keys   []string
	fields map[string]*node
	items  []*node
}

func parse(decoder *json.Decoder) (*node, error) {
	token, err := decoder.Token()
	if err != nil {
		return nil, err
	}
	delimiter, ok := token.(json.Delim)
	if !ok {
		return &node{}, nil
	}
	n := &node{fields: map[string]*node{}}
	for decoder.More() {
		if delimiter == '{' {
			token, err := decoder.Token()
			if err != nil {
				return nil, err
			}
			key, _ := token.(string)
			value, err := parse(decoder)
			if err != nil {
				return nil, err
			}
			if _, seen := n.fields[key]; !seen {
				n.keys = append(n.keys, key)
			}
			n.fields[key] = value
		} else {
			value, err := parse(decoder)
			if err != nil {
				return nil, err
			}
			n.items = append(n.items, value)
		}
	}
	_, err = decoder.Token()
	return n, err
}

// keyed is a Record of any value type.
type keyed interface{ Keys() []string }

var keyedType = reflect.TypeFor[keyed]()

// recordOrder reports a record object of the decoded value whose keys are not in the order the original JSON
// states them, or a Go map, which cannot keep that order.
func recordOrder(value any, original []byte) error {
	tree, err := parse(json.NewDecoder(bytes.NewReader(original)))
	if err != nil {
		return err
	}
	return walk(reflect.ValueOf(value), tree, "")
}

func walk(v reflect.Value, n *node, path string) error {
	if !v.IsValid() || n == nil {
		return nil
	}
	if v.Kind() == reflect.Slice && v.Type().Implements(keyedType) {
		keys := v.Interface().(keyed).Keys()
		if !slices.Equal(keys, n.keys) {
			return fmt.Errorf("%s: the record's keys are reordered", place(path))
		}
		for i := range v.Len() {
			if err := walk(v.Index(i).FieldByName("Value"), n.fields[keys[i]], path+"/"+keys[i]); err != nil {
				return err
			}
		}
		return nil
	}
	switch v.Kind() {
	case reflect.Pointer:
		if v.IsNil() {
			return nil
		}
		return walk(v.Elem(), n, path)
	case reflect.Map:
		if len(n.keys) > 1 {
			return fmt.Errorf("%s: a Go map does not keep the order of the record's keys", place(path))
		}
		return nil
	case reflect.Slice, reflect.Array:
		for i := range min(v.Len(), len(n.items)) {
			if err := walk(v.Index(i), n.items[i], fmt.Sprintf("%s/%d", path, i)); err != nil {
				return err
			}
		}
		return nil
	case reflect.Struct:
		if strings.HasPrefix(v.Type().Name(), "Nullable[") {
			if v.FieldByName("Present").Bool() && !v.FieldByName("Null").Bool() {
				return walk(v.FieldByName("Value"), n, path)
			}
			return nil
		}
		for i := range v.NumField() {
			name, _, _ := strings.Cut(v.Type().Field(i).Tag.Get("json"), ",")
			if name == "" || name == "-" {
				continue
			}
			if err := walk(v.Field(i), n.fields[name], path+"/"+name); err != nil {
				return err
			}
		}
		return nil
	}
	return nil
}
