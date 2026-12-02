FROM python:3.12-slim
WORKDIR /opt/a2context
RUN install -d -o 10001 -g 10001 -m 0750 /state
COPY integrations/ambient/src/a2context_ambient/*.py a2context_ambient/
COPY LICENSE /usr/share/licenses/a2context/LICENSE
USER 10001:10001
ENTRYPOINT ["python", "-B", "-m", "a2context_ambient", "--ambient-state", "/state/ambient.sqlite"]
