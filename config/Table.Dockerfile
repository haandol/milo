# The local canonical table's server: AWS's DynamoDB Local with a data directory its own user can write, which a
# named volume mounted there takes over.
FROM public.ecr.aws/aws-dynamodb-local/aws-dynamodb-local:3.3.0@sha256:d89f8fcc6b1a39cb35976c248ed42a28c66ae00dc043099210f5571e42648ab4
USER root
RUN mkdir /data && chown dynamodblocal:dynamodblocal /data
USER dynamodblocal
