all:
	npm run build

bump:
	npm version --no-git-tag-version patch

pub: all upload

upload:
	cp ./README.md ./dist/
	cd dist && npm publish --access public
