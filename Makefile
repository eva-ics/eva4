default:
	@echo "Use cargo build or make docker-cross"

docker-cross:
	cd docker.cross && \
		docker build -t velortech/eva4-cross-aarch64 . -f Dockerfile.rust.aarch64 && \
		docker build -t velortech/eva4-cross-x86_64 . -f Dockerfile.rust.x86_64
